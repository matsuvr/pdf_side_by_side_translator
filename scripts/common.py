"""Shared helpers for build and fixture scripts."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
WORK = ROOT / ".work"
MAC = sys.platform == "darwin"
PRODUCT = "Offline PDF Translator"
EXE = "offline-pdf-translator"
TARGET = "macos-arm64" if MAC else "windows-x64"
OUTPUT = ROOT / "build/native" / TARGET


def model_spec():
    return json.loads((ROOT / "deps/models.json").read_text(encoding="utf-8"))


def run(args, cwd=ROOT, **kwargs):
    subprocess.run([str(x) for x in args], cwd=cwd, check=True, **kwargs)


def sha256(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def download(url, destination):
    if not destination.exists():
        destination.parent.mkdir(parents=True, exist_ok=True)
        partial = destination.with_suffix(destination.suffix + ".partial")
        with urllib.request.urlopen(url, timeout=120) as response, partial.open("wb") as output:
            shutil.copyfileobj(response, output)
        partial.replace(destination)


def viewer_version():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"], cwd=ROOT))
    return next(p["version"] for p in metadata["packages"] if p["name"] == "pdf-windows-viewer")


def ocr_models():
    from image_reading_assets import catalog

    _, models = catalog()
    for key, _, _, digest in models:
        yield Path("tessdata") / (key + ".traineddata"), digest


def verify_ocr_models(resources):
    for relative, digest in ocr_models():
        path = resources / relative
        if not path.is_file() or sha256(path) != digest:
            raise ValueError(f"Missing or invalid OCR model: {path}")


def copy_model(source, target):
    """Copy only model bytes so macOS quarantine attributes cannot enter the archive."""
    target.parent.mkdir(parents=True, exist_ok=True)
    with source.open("rb") as src, target.open("wb") as dst:
        shutil.copyfileobj(src, dst, length=1024 * 1024)


def stage_resources(output, model):
    from collect_notices import collect

    spec = model_spec()
    if sha256(model) != spec["sha256"]:
        raise ValueError(f"Model checksum mismatch: {model}")
    copy_model(model, output / spec["filename"])
    for relative, _ in ocr_models():
        copy_model(WORK / "resources" / relative, output / relative)
    verify_ocr_models(output)
    shutil.copyfile(ROOT / "LICENSE", output / "LICENSE")
    for filename in ("PLaMo-Community-ja.txt", "PLaMo-Community-en.txt", "Rust-1.100.0-COPYRIGHT-library.html"):
        shutil.copyfile(ROOT / "licenses" / filename, output / filename)
    (output / "THIRD_PARTY_NOTICES.txt").write_text(collect(), encoding="utf-8")
