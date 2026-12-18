"""Build the native release packages on the target OS."""
import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
from xml.sax.saxutils import quoteattr
from common import (EXE, MAC, OUTPUT, PRODUCT, ROOT, TARGET, model_spec, run, sha256,
                    stage_resources, verify_ocr_models, viewer_version)
from generate_icons import png


def verify_windows_startup(restored):
    import ctypes
    from ctypes import wintypes

    exe = restored / (EXE + ".exe")
    for name in (exe.name, "pdf_ocr.dll", model_spec()["filename"]):
        if not (restored / name).is_file():
            raise RuntimeError(f"Windows package is missing {name}")
    verify_ocr_models(restored)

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
                print(f"Verified Windows startup from the unpacked MSIX in {elapsed:.2f}s", file=sys.stderr)
                return
            time.sleep(0.1)
        raise RuntimeError("Extracted Windows viewer did not open its main window on the packaging desktop")
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()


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
    version = viewer_version()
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


def build_msix(dist, model, certificate):
    if not re.fullmatch(r"[A-Fa-f0-9]{40}", certificate):
        raise ValueError("Expected a Windows certificate thumbprint.")
    signtool = find_windows_sdk_tool("signtool.exe")
    makeappx = find_windows_sdk_tool("makeappx.exe")
    publisher = windows_publisher(certificate)
    dist.mkdir(parents=True, exist_ok=True)
    installer = dist / "offline-pdf-translator-windows-x64.msix"
    if installer.exists():
        raise FileExistsError(installer)
    with tempfile.TemporaryDirectory(dir=dist) as temp:
        temp = Path(temp)
        target = "x86_64-pc-windows-msvc"
        run(["cargo", "rustc", "--release", "--locked", "--target", target,
             "--target-dir", ROOT / "target", "-p", "pdf-windows-viewer", "--bin", EXE,
             "--", "-C", "target-feature=+crt-static"])
        stage = temp / "payload"
        stage_resources(stage, model)
        shutil.copy2(ROOT / "target" / target / "release" / (EXE + ".exe"), stage)
        shutil.copy2(ROOT / "build/native/reader-ocr/bin/pdf_ocr.dll", stage)
        for binary in [stage / (EXE + ".exe"), stage / "pdf_ocr.dll"]:
            sign_windows(signtool, binary, certificate)
        msix = temp / installer.name
        write_windows_installer(stage, msix, makeappx, publisher)
        sign_windows(signtool, msix, certificate)
        restored = temp / "展開 テスト"
        run([makeappx, "unpack", "/p", msix, "/d", restored, "/no"])
        for file in stage.rglob("*"):
            if file.is_file() and sha256(file) != sha256(restored / file.relative_to(stage)):
                raise RuntimeError("MSIX verification failed: " + file.name)
        verify_windows_startup(restored)
        msix.rename(installer)
    return installer


def release_directory():
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT).strip():
        raise ValueError("Commit reviewed changes before creating a release.")
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    return ROOT / "dist" / (TARGET + "-release") / revision[:12]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model-file", type=Path, default=ROOT / model_spec()["filename"],
                        help="PLaMo GGUF (defaults to the model in the repository root)")
    if MAC:
        from mac_store import build_archive
        parser.add_argument("--team", help="Apple team ID for automatic signing. Omit for local testing.")
        parser.add_argument("--build-number", default="1", help="Mac CFBundleVersion")
        args = parser.parse_args()
        output = release_directory() / args.build_number if args.team else OUTPUT
        return build_archive(output, args.model_file, args.build_number, args.team)
    if sys.platform == "win32":
        parser.add_argument("--windows-cert", required=True,
                            help="Code-signing certificate thumbprint in CurrentUser\\My")
        args = parser.parse_args()
        return build_msix(release_directory(), args.model_file, args.windows_cert)
    parser.error("Run on Apple Silicon macOS or Windows x64.")


if __name__ == "__main__":
    print(main())
