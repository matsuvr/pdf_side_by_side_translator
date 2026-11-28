#!/usr/bin/env python3
"""Prepare the Windows OCR backend and its pinned recognition models at build time."""
from concurrent.futures import ThreadPoolExecutor
from common import WORK, download, run, sha256
import subprocess
from image_reading_assets import catalog, strip_script_dictionary

SOURCES = {
    "Tesseract": ("https://github.com/tesseract-ocr/tesseract", "64eab6c457b2337dd690746a5fde5c222b40d5f8"),
    "Leptonica": ("https://github.com/DanBloomberg/leptonica", "63aef18d98432b8582a1565e241f7bd2ee9cc8d9"),
    "CLD2": ("https://github.com/CLD2Owners/cld2", "b56fa78a2fe44ac2851bae5bf4f4693a0644da7b"),
}
REVISION = "87416418657359cb625c412a48b6e1d6d41c29bd"

def checkout(url, revision, path):
    if not (path / ".git").is_dir():
        path.mkdir(parents=True, exist_ok=True)
        run(["git", "init", "-q"], cwd=path)
    head = subprocess.run(["git", "rev-parse", "--verify", "HEAD"], cwd=path,
                          capture_output=True, text=True)
    if head.returncode:
        run(["git", "fetch", "--depth=1", url, revision], cwd=path)
        run(["git", "checkout", "--detach", revision], cwd=path)
    elif head.stdout.strip() != revision:
        raise RuntimeError(f"Unexpected upstream revision in {path}")
    run(["git", "diff", "--quiet", "HEAD", "--"], cwd=path)


def prepare_image_reading():
    for name, (url, revision) in SOURCES.items():
        checkout(url, revision, WORK / "src" / name)
    _, models = catalog()
    def fetch(row):
        lang, digest, size, output_digest = row
        name = lang + ".traineddata"
        target = WORK / "resources/tessdata" / name
        if target.is_file() and sha256(target) == output_digest:
            return
        source = WORK / "downloads/ocr-original" / name if lang.startswith("script/") else target
        download(f"https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/{REVISION}/{name}", source)
        if sha256(source) != digest:
            raise RuntimeError("OCR SHA-256 mismatch: " + lang)
        if source.stat().st_size != int(size):
            raise RuntimeError("Unexpected model size: " + lang)
        if source != target:
            target.parent.mkdir(parents=True, exist_ok=True)
            tmp = target.with_suffix(".partial")
            tmp.write_bytes(strip_script_dictionary(source.read_bytes()))
            if sha256(tmp) != output_digest:
                tmp.unlink()
                raise RuntimeError("Derived OCR SHA-256 mismatch: " + lang)
            tmp.replace(target)
    with ThreadPoolExecutor(max_workers=8) as pool:
        list(pool.map(fetch, models))


if __name__ == "__main__":
    prepare_image_reading()
