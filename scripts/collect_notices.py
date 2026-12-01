"""Collect the actual target's Rust, embedded asset and native runtime notices."""
import argparse
import json
from pathlib import Path
import subprocess
from build import MAC, ROOT

def license_files(directory):
    names = ("license", "licence", "copying", "notice", "thirdpartynotices", "copyright")
    return sorted(p for p in directory.rglob("*") if p.is_file() and
                  (p.name.lower().startswith(names) or "_license" in p.name.lower())
                  and p.suffix.lower() not in (".rs", ".cpp", ".h", ".json", ".py")
                  and ".git" not in p.parts)

def collect():
    target = "aarch64-apple-darwin" if MAC else "x86_64-pc-windows-msvc"
    def cargo(*args):
        return subprocess.check_output(["cargo", *args], cwd=ROOT, encoding="utf-8")
    package = "pdf-windows-viewer"
    tree = cargo("tree", "--locked", "-p", package, "--target", target, "--edges",
                 "normal", "--prefix", "none", "--format", "{p}", "--no-dedupe")
    selected = {line.partition(" (")[0] for line in tree.splitlines()}
    packages = json.loads(cargo("metadata", "--locked", "--filter-platform", target, "--format-version", "1"))
    notices = {}
    inventory = []
    def add(label, files):
        for path in files:
            text = path.read_text(encoding="utf-8-sig", errors="replace").strip()
            if text:
                owners = notices.setdefault(text, [])
                if label not in owners:
                    owners.append(label)
    for p in sorted(packages["packages"], key=lambda p: p["name"]):
        if not p["source"]: continue
        label = f"{p['name']} v{p['version']}"
        if label not in selected: continue
        inventory.append(label + "  " + str(p["license"]))
        directory = Path(p["manifest_path"]).parent
        files = license_files(directory)
        if p["source"].startswith("git+https://github.com/zed-industries/zed.git"):
            # On Windows, Git can check out the license symlink as plain text.
            files = [directory.parent.parent / "LICENSE-APACHE"
                     if path.read_text(encoding="utf-8-sig", errors="replace").strip() == "../../LICENSE-APACHE"
                     else path for path in files]
        add(label, files)
    if MAC:
        from prepare_llama import REV
        upstream = ROOT / ".work" / ("llama-" + REV)
        add("llama.cpp / ggml " + REV, [upstream / "LICENSE", *license_files(upstream / "licenses")])
        add("Apple clang compiler-rt", [ROOT / "licenses/LLVM-compiler-rt.txt"])
    ocr_sources = ROOT / ".work/src"
    add("Tesseract 5.5.0 / tessdata_fast (OCR recognition models)", [ocr_sources / "Tesseract/LICENSE"])
    add("Leptonica 1.85.0", [ocr_sources / "Leptonica/leptonica-license.txt"])
    add("CLD2", [ocr_sources / "CLD2/LICENSE"])
    add("GPUIFileManager (model picker address bar)", [ROOT / "licenses/GPUIFileManager-MIT.txt"])
    add("Microsoft Fluent System Icons", [ROOT / "licenses/Fluent-System-Icons-MIT.txt"])
    sections = ["Offline PDF Translator — Built with PLaMo", target, "\n".join(inventory)]
    sections.extend("--- " + ", ".join(owners) + " ---\n" + text for text, owners in notices.items())
    return "\n\n".join(sections) + "\n"

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.write_text(collect(), encoding="utf-8")
