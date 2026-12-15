"""Build the native release packages on the target OS."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
import zipfile
from xml.sax.saxutils import quoteattr
from build import MAC, ROOT, TARGET, PRODUCT, EXE, build, copy_model, stage_reader_files, run
from common import model_spec, sha256
from generate_icons import png


def verify_windows_startup(restored):
    import ctypes
    from ctypes import wintypes

    exe = restored / (EXE + ".exe")
    for name in (exe.name, "pdf_ocr.dll", model_spec()["filename"]):
        if not (restored / name).is_file():
            raise RuntimeError(f"Windows archive is missing {name}")

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    callback = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    user32.EnumWindows.argtypes = [callback, wintypes.LPARAM]
    user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    user32.IsWindowVisible.argtypes = [wintypes.HWND]
    user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
    user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    system = Path(os.environ["SystemRoot"])
    env = dict(os.environ, PATH=os.pathsep.join((str(system / "System32"), str(system))))
    started = time.monotonic()
    process = subprocess.Popen([exe], cwd=restored.parent, env=env)
    hwnd = None

    @callback
    def find_main_window(window, _):
        nonlocal hwnd
        pid = wintypes.DWORD()
        user32.GetWindowThreadProcessId(window, ctypes.byref(pid))
        if pid.value == process.pid and user32.IsWindowVisible(window):
            title = ctypes.create_unicode_buffer(128)
            user32.GetWindowTextW(window, title, len(title))
            if title.value == PRODUCT:
                hwnd = window
                return False
        return True

    try:
        while time.monotonic() - started < 45:
            code = process.poll()
            if code is not None:
                raise RuntimeError(f"Extracted Windows viewer exited before opening (0x{code & 0xffffffff:08X})")
            user32.EnumWindows(find_main_window, 0)
            if hwnd is not None:
                elapsed = time.monotonic() - started
                if not user32.PostMessageW(hwnd, 0x0010, 0, 0):
                    raise ctypes.WinError(ctypes.get_last_error())
                if process.wait(timeout=10) != 0:
                    raise RuntimeError("Extracted Windows viewer failed during shutdown")
                print(f"Verified Windows startup from the extracted ZIP in {elapsed:.2f}s", file=sys.stderr)
                return
            time.sleep(0.1)
        raise RuntimeError("Extracted Windows viewer did not open its main window on the packaging desktop")
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()


def write_verified_archive(stage, destination):
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        archive = Path(temp) / "release.zip"
        restored = Path(temp) / "展開 テスト"
        if MAC:
            run(["ditto", "-c", "-k", stage, archive])
            run(["ditto", "-x", "-k", archive, restored])
            run(["codesign", "--verify", "--deep", "--strict", restored / (PRODUCT + ".app")])
        else:
            with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
                for file in stage.rglob("*"):
                    if file.is_file():
                        z.write(file, file.relative_to(stage))
            with zipfile.ZipFile(archive) as z:
                z.extractall(restored)
        for file in stage.rglob("*"):
            if file.is_file() and sha256(file) != sha256(restored / file.relative_to(stage)):
                raise RuntimeError("Archive verification failed: " + file.name)
        if not MAC:
            verify_windows_startup(restored)
        archive.rename(destination)


def find_windows_sdk_tool(name):
    on_path = shutil.which(name)
    if on_path:
        return Path(on_path)
    sdk_dir = os.environ.get("WindowsSdkDir")
    if not sdk_dir:
        sdk_dir = Path(os.environ["ProgramFiles(x86)"]) / "Windows Kits/10"
    candidates = [path for path in (Path(sdk_dir) / "bin").glob(f"*/x64/{name}")
                  if re.fullmatch(r"[0-9]+(?:\.[0-9]+){3}", path.parent.parent.name)
                  and path.is_file()]
    if candidates:
        return max(candidates, key=lambda path: tuple(map(int, path.parent.parent.name.split("."))))
    raise FileNotFoundError(f"Install the Windows SDK or add {name} to PATH.")


def windows_publisher(certificate):
    env = dict(os.environ, PDF_TRANSLATOR_SIGNING_THUMBPRINT=certificate)
    return subprocess.check_output([
        "powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
        "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); "
        "(Get-Item -LiteralPath ('Cert:\\CurrentUser\\My\\' + "
        "$env:PDF_TRANSLATOR_SIGNING_THUMBPRINT) -ErrorAction Stop).Subject",
    ], cwd=ROOT, env=env, encoding="utf-8").strip()


def write_windows_installer(stage, destination, makeappx, publisher):
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"], cwd=ROOT))
    version = next(p["version"] for p in metadata["packages"] if p["name"] == "pdf-windows-viewer")
    if (not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version)
            or any(int(part) > 65535 for part in version.split("."))):
        raise ValueError(f"MSIX requires a three-part version with components in 0..65535: {version}")
    template = (ROOT / "apps/windows/AppxManifest.xml.in").read_text(encoding="utf-8")
    manifest = template.format(publisher=quoteattr(publisher), version=version + ".0", executable=EXE + ".exe")
    (stage / "AppxManifest.xml").write_text(manifest, encoding="utf-8")
    assets = stage / "Assets"
    assets.mkdir()
    for name, size in (("StoreLogo", 50), ("Square44x44Logo", 44), ("Square150x150Logo", 150)):
        (assets / (name + ".png")).write_bytes(png(size))
    run([makeappx, "pack", "/d", stage, "/p", destination, "/no"])


def sign_windows(signtool, binary, certificate):
    run([signtool, "sign", "/sha1", certificate, "/fd", "SHA256", binary])
    run([signtool, "verify", "/pa", binary])


def package(args):
    if args.target != TARGET + "-release":
        raise ValueError("Package on the target operating system.")
    if (args.mac_identity or args.notary_profile) and not MAC:
        raise ValueError("Apple signing requires a Mac.")
    if args.notary_profile and not args.mac_identity:
        raise ValueError("Notarization requires --mac-identity.")
    if args.windows_cert and (sys.platform != "win32" or not re.fullmatch(r"[A-Fa-f0-9]{40}", args.windows_cert)):
        raise ValueError("Expected a Windows certificate thumbprint.")
    if args.windows_installer and (sys.platform != "win32" or not args.windows_cert):
        raise ValueError("MSIX packaging requires Windows and --windows-cert.")
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT).strip():
        raise ValueError("Commit reviewed changes before creating a release archive.")
    signtool = find_windows_sdk_tool("signtool.exe") if args.windows_cert else None
    makeappx = find_windows_sdk_tool("makeappx.exe") if args.windows_installer else None
    publisher = windows_publisher(args.windows_cert) if makeappx else None
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    dist = ROOT / "dist" / args.target / revision[:12]
    dist.mkdir(parents=True, exist_ok=True)
    archive = dist / ("offline-pdf-translator-" + args.target + ".zip")
    installer = dist / "offline-pdf-translator-windows-x64.msix"
    destinations = [archive, installer] if makeappx else [archive]
    for destination in destinations:
        if destination.exists():
            raise FileExistsError(destination)
    with tempfile.TemporaryDirectory(dir=dist) as temp:
        temp = Path(temp)
        stage = temp / "payload"
        build(stage)
        copy_model(args.model_file, stage)
        stage_reader_files(stage)
        (stage / "BUILD-INFO.json").write_text(json.dumps({"commit": revision, "target": args.target,
            "cargo_lock_sha256": sha256(ROOT / "Cargo.lock")}, indent=2) + "\n")
        bundle = stage / (PRODUCT + ".app")
        if MAC and args.mac_identity:
            for item in [bundle / "Contents/Frameworks/libpdf_ocr.dylib", bundle]:
                run(["codesign", "--force", "--options", "runtime", "--timestamp", "--sign", args.mac_identity, item])
            if args.notary_profile:
                submission = Path(temp) / "notary.zip"
                run(["ditto", "-c", "-k", "--keepParent", bundle, submission])
                run(["xcrun", "notarytool", "submit", submission, "--keychain-profile", args.notary_profile, "--wait"])
                run(["xcrun", "stapler", "staple", bundle])
        if signtool:
            for binary in [stage / (EXE + ".exe"), stage / "pdf_ocr.dll"]:
                sign_windows(signtool, binary, args.windows_cert)
        write_verified_archive(stage, temp / archive.name)
        if makeappx:
            msix = temp / installer.name
            write_windows_installer(stage, msix, makeappx, publisher)
            sign_windows(signtool, msix, args.windows_cert)
        for destination in destinations:
            (temp / destination.name).rename(destination)
    for destination in destinations:
        print(destination)

if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--target", default=TARGET + "-release")
    p.add_argument("--model-file", required=True, type=Path)
    p.add_argument("--windows-cert", help="Code-signing certificate thumbprint in CurrentUser\\My")
    p.add_argument("--windows-installer", action="store_true",
                   help="Build a signed MSIX alongside the ZIP (requires --windows-cert)")
    p.add_argument("--mac-identity")
    p.add_argument("--notary-profile")
    package(p.parse_args())
