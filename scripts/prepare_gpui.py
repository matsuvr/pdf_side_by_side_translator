"""Stage the locked GPUI sources for the macOS build without changing Cargo's cache."""
import json
import subprocess

from common import ROOT, WORK, sha256

PATCH = ROOT / "deps/patches/gpui-macos-public-api.patch"
VENDOR = WORK / "macos-vendor"
CONFIG = WORK / "macos-cargo.toml"
STAMP = WORK / "macos-vendor.json"


def prepare():
    # Cargo treats git checkouts as immutable. Use an isolated directory source and
    # record the checksum of exactly the one file changed by the reviewed patch.
    gpui = VENDOR / "gpui_macos"
    manifest = gpui / ".cargo-checksum.json"
    window = "src/window.rs"
    inputs = [str(ROOT), sha256(ROOT / "Cargo.lock"), sha256(PATCH)]
    if STAMP.is_file() and CONFIG.is_file() and (gpui / window).is_file():
        if json.loads(STAMP.read_text()) == inputs + [sha256(gpui / window), sha256(CONFIG)]:
            return CONFIG
    result = subprocess.run(["cargo", "vendor", "--locked", VENDOR], cwd=ROOT,
                            capture_output=True, text=True)
    if result.returncode:
        raise RuntimeError(result.stderr)
    checksums = json.loads(manifest.read_text())
    if checksums["files"][window] != sha256(gpui / window):
        raise RuntimeError("Unexpected GPUI source before patching")
    subprocess.run(["git", "apply", "--no-index", PATCH], cwd=gpui, check=True)
    checksums["files"][window] = sha256(gpui / window)
    manifest.write_text(json.dumps(checksums))
    CONFIG.write_text(result.stdout)
    STAMP.write_text(json.dumps(inputs + [checksums["files"][window], sha256(CONFIG)]))
    return CONFIG


if __name__ == "__main__":
    print(prepare())
