"""Build and inspect a Mac App Store archive. Never upload or submit it."""
import os
import platform
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from common import EXE, PRODUCT, ROOT, model_spec, run, sha256, stage_resources, verify_ocr_models, viewer_version
from prepare_gpui import prepare

MAC = ROOT / "apps/macos"
ARCHIVE = "OfflinePDFTranslator.xcarchive"
BUNDLE_ID = "io.github.matsuvr.offline-pdf-translator"
PRIVATE_APIS = (
    "_CFPrefsSetReadOnly", "SecTranslocateCreateOriginalPathForURL",
    "_opaqueRectForWindowMoveWhenInTitlebar", "_windowRestorationOptions", "_zoomFill:",
    "_windowResizeNorthWestSouthEastCursor", "_windowResizeNorthEastSouthWestCursor",
)


def read_plist(path):
    return plistlib.loads(path.read_bytes())


def check_binary(binary):
    arch = subprocess.check_output(["lipo", "-archs", binary], text=True).strip()
    if arch != "arm64":
        raise ValueError(f"Unexpected architecture: {arch}")
    libraries = subprocess.check_output(["otool", "-L", binary], text=True)
    for line in libraries.splitlines()[1:]:
        dep = line.strip().split(" (")[0]
        if not dep.startswith(("/System/Library/Frameworks/", "/usr/lib/")):
            raise ValueError(f"Unexpected dependency: {dep}")
    commands = subprocess.check_output(["otool", "-l", binary], text=True)
    if not re.search(r"\bminos 14\.0\b", commands):
        raise ValueError(f"Unexpected macOS deployment target in {binary.name}")
    paths = re.findall(r"cmd LC_RPATH\s+cmdsize \d+\s+path (.+?) \(offset", commands)
    if paths:
        raise ValueError(f"Unexpected runpaths in {binary.name}: {paths}")
    data = binary.read_bytes()
    for api in PRIVATE_APIS:
        if api.encode() in data:
            raise ValueError(f"Private API found in {binary.name}: {api}")


def verify(archive, version, number, team=None):
    record = read_plist(archive / "Info.plist")["ApplicationProperties"]
    if record["CFBundleIdentifier"] != BUNDLE_ID or record["ApplicationPath"] != f"Applications/{PRODUCT}.app":
        raise ValueError("Expected a single viewer application in the Xcode archive")
    app = archive / "Products" / record["ApplicationPath"]
    for entry in subprocess.check_output(["xattr", "-r", app], text=True).splitlines():
        if entry.endswith(": com.apple.quarantine"):
            raise ValueError(f"App Store rejects quarantined files (ITMS-91109): {entry}")
    contents = app / "Contents"
    resources = contents / "Resources"
    info = read_plist(contents / "Info.plist")
    expected = dict(CFBundleIdentifier=BUNDLE_ID, CFBundleShortVersionString=version,
                    CFBundleVersion=number, CFBundleExecutable=EXE, LSMinimumSystemVersion="14.0",
                    LSApplicationCategoryType="public.app-category.productivity")
    for key, value in expected.items():
        if info.get(key) != value:
            raise ValueError(f"Unexpected {key}: {info.get(key)!r}")
    run(["codesign", "--verify", "--deep", "--strict", app])
    signed = plistlib.loads(subprocess.check_output(["codesign", "-d", "--entitlements", "-", "--xml", app]))
    allowed = read_plist(MAC / "Viewer.entitlements")
    if any(signed.get(k) != v for k, v in allowed.items()) or any(
            k.startswith("com.apple.security.") and k not in allowed and v for k, v in signed.items()):
        raise ValueError(f"Unexpected viewer entitlements: {signed}")
    if team and (record.get("Team") != team or not record.get("SigningIdentity")):
        raise ValueError("Unexpected signing team")
    check_binary(contents / "MacOS" / EXE)
    spec = model_spec()
    if sha256(resources / spec["filename"]) != spec["sha256"]:
        raise ValueError("Archived model checksum mismatch")
    verify_ocr_models(resources)
    if read_plist(resources / "PrivacyInfo.xcprivacy") != read_plist(MAC / "PrivacyInfo.xcprivacy"):
        raise ValueError("Unexpected privacy manifest")
    for filename in (info["CFBundleIconFile"], "PLaMo-Community-ja.txt", "PLaMo-Community-en.txt",
                     "LICENSE", "THIRD_PARTY_NOTICES.txt", "Rust-1.100.0-COPYRIGHT-library.html"):
        if not (resources / filename).stat().st_size:
            raise ValueError(f"Empty {filename}")
    return app


def make_archive(stage, archive, version, number, team):
    signing = ([f"DEVELOPMENT_TEAM={team}", "-allowProvisioningUpdates"]
               if team else ["CODE_SIGN_IDENTITY=-", "DEVELOPMENT_TEAM="])
    run(["xcodebuild", "archive", "-project", MAC / "OfflinePDFTranslator.xcodeproj",
         "-scheme", "OfflinePDFTranslator", "-configuration", "Release",
         "-destination", "generic/platform=macOS", "-derivedDataPath", stage / "DerivedData",
         "-archivePath", archive, "CODE_SIGN_INJECT_BASE_ENTITLEMENTS=NO",
         f"VIEWER_STAGE={stage}", f"MARKETING_VERSION={version}", f"CURRENT_PROJECT_VERSION={number}",
         *signing])
    verify(archive, version, number, team)


def build_archive(output, model, number, team):
    if platform.machine() != "arm64" or sys.platform != "darwin":
        raise RuntimeError("Build the macOS viewer on Apple Silicon.")
    if not re.fullmatch(r"[1-9][0-9]{0,3}", number):
        raise ValueError("Use a positive Mac build number from 1 to 9999.")
    if team is not None and not re.fullmatch(r"[A-Z0-9]{10}", team):
        raise ValueError("Invalid Apple development team ID.")
    version = viewer_version()
    output.mkdir(parents=True, exist_ok=True)
    archive = output / ARCHIVE
    if archive.exists() and team:
        raise FileExistsError(archive)
    env = dict(os.environ, MACOSX_DEPLOYMENT_TARGET="14.0")
    if subprocess.run(["xcrun", "--sdk", "macosx", "metal", "--version"],
                      env=env, capture_output=True).returncode:
        env["TOOLCHAINS"] = "Metal"
    run([sys.executable, ROOT / "scripts/prepare_llama.py"], env=env)
    target = ROOT / "target/macos"
    run(["cargo", "--config", prepare(), "build", "--locked", "--release", "--target-dir", target,
         "-p", "pdf-windows-viewer", "--bin", EXE], env=env)
    with tempfile.TemporaryDirectory(dir=output) as temp:
        stage = Path(temp)
        resources = stage / "Resources"
        stage_resources(resources, model)
        shutil.copyfile(ROOT / "resources/app-icon.icns", resources / "app-icon.icns")
        shutil.copyfile(MAC / "PrivacyInfo.xcprivacy", resources / "PrivacyInfo.xcprivacy")
        shutil.copyfile(target / "release" / EXE, stage / EXE)
        make_archive(stage, stage / ARCHIVE, version, number, team)
        if archive.exists():
            archive.rename(stage / "previous.xcarchive")
        (stage / ARCHIVE).rename(archive)
    return archive
