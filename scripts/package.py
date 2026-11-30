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
from build import MAC, ROOT, TARGET, PRODUCT, EXE, build, copy_model, model_spec, stage_reader_files, run
from common import sha256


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
                if not user32.PostMessageW(hwnd, 0x0010, 0, 0):  # WM_CLOSE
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


def find_makensis():
    on_path = shutil.which("makensis.exe")
    if on_path:
        return Path(on_path)
    for variable in ("ProgramFiles(x86)", "ProgramFiles"):
        if directory := os.environ.get(variable):
            candidate = Path(directory) / "NSIS" / "makensis.exe"
            if candidate.is_file():
                return candidate
    raise FileNotFoundError("Install NSIS 3 or add its makensis.exe to PATH.")


def write_windows_installer(stage, destination, makensis):
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"], cwd=ROOT))
    version = next(p["version"] for p in metadata["packages"] if p["name"] == "pdf-windows-viewer")
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise ValueError(f"Installer requires a three-part version: {version}")
    files = sorted(stage.iterdir())
    for file in files:
        if not file.is_file() or not re.fullmatch(r"[a-zA-Z0-9_.-]+", file.name):
            raise ValueError(f"Expected a Windows payload file with a simple name: {file}")
    manifest = destination.parent / "payload.nsh"
    manifest.write_text(''.join(f'!insertmacro PayloadFile "{file.name}"\n' for file in files),
                        encoding="ascii")
    size_kib = (sum(file.stat().st_size for file in files) + 1023) // 1024
    run([makensis, "/WX", "/INPUTCHARSET", "UTF8", f"/DVERSION={version}",
         f"/DPLATFORM_PAYLOAD={stage}", f"/DPAYLOAD_LIST={manifest}",
         f"/DSIZE_KIB={size_kib}", f"/DSETUP_FILE={destination}",
         ROOT / "apps/windows/installer.nsi"])


def sign_windows(binary, certificate):
    run(["signtool", "sign", "/sha1", certificate, "/fd", "SHA256", binary])
    run(["signtool", "verify", "/pa", binary])


def package(args):
    if args.target != TARGET + "-release":
        raise ValueError("Package on the target operating system.")
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT).strip():
        raise ValueError("Commit reviewed changes before creating a release archive.")
    if (args.mac_identity or args.notary_profile) and not MAC:
        raise ValueError("Apple signing requires a Mac.")
    if args.notary_profile and not args.mac_identity:
        raise ValueError("Notarization requires --mac-identity.")
    if args.windows_cert and (MAC or not re.fullmatch(r"[A-Fa-f0-9]{40}", args.windows_cert)):
        raise ValueError("Expected a Windows certificate thumbprint.")
    if args.windows_installer and sys.platform != "win32":
        raise ValueError("NSIS packaging requires Windows.")
    makensis = find_makensis() if args.windows_installer else None
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    dist = ROOT / "dist" / args.target / revision[:12]
    dist.mkdir(parents=True, exist_ok=True)
    archive = dist / ("offline-pdf-translator-" + args.target + ".zip")
    installer = dist / "offline-pdf-translator-windows-x64-setup.exe"
    destinations = [archive, installer] if makensis else [archive]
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
            for item in [bundle / "Contents/Frameworks/libpdf_ocr.dylib", bundle / "Contents/Frameworks/libpdf_reader.dylib", bundle]:
                run(["codesign", "--force", "--options", "runtime", "--timestamp", "--sign", args.mac_identity, item])
            if args.notary_profile:
                submission = Path(temp) / "notary.zip"
                run(["ditto", "-c", "-k", "--keepParent", bundle, submission])
                run(["xcrun", "notarytool", "submit", submission, "--keychain-profile", args.notary_profile, "--wait"])
                run(["xcrun", "stapler", "staple", bundle])
        if args.windows_cert:
            for binary in [stage / (EXE + ".exe"), stage / "pdf_ocr.dll"]:
                sign_windows(binary, args.windows_cert)
        write_verified_archive(stage, temp / archive.name)
        if makensis:
            setup = temp / installer.name
            write_windows_installer(stage, setup, makensis)
            if args.windows_cert:
                sign_windows(setup, args.windows_cert)
        for destination in destinations:
            (temp / destination.name).rename(destination)
    for destination in destinations:
        print(destination)

if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--target", default=TARGET + "-release")
    p.add_argument("--model-file", required=True, type=Path)
    p.add_argument("--windows-cert")
    p.add_argument("--windows-installer", action="store_true", help="Build an NSIS installer alongside the ZIP")
    p.add_argument("--mac-identity")
    p.add_argument("--notary-profile")
    package(p.parse_args())
