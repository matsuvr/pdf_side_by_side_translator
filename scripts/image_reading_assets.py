"""Validate the OCR roster and prepare the script models."""
import re
import struct

from common import ROOT

AUTO_MODELS = {"osd", "script/Latin", "script/Cyrillic", "script/Arabic", "script/Devanagari"}


def rows(path):
    return [line.split("\t") for line in path.read_text(encoding="utf-8").splitlines()
            if line and not line.startswith("#")]


def catalog():
    langs = rows(ROOT / "deps/image_reading_languages.tsv")
    models = rows(ROOT / "deps/image_reading_models.tsv")
    if len(langs) != 53 or len({row[0] for row in langs}) != 53:
        raise ValueError("Expected 53 distinct PLaMo language tags")
    for tag, key, label, scripts in langs:
        if not re.fullmatch(r"[a-z]+(?:-[a-z]+)?", tag) or not label or any(c in label for c in '"\\'):
            raise ValueError("Invalid language entry: " + tag)
        if not re.fullmatch(r"[A-Z][a-z]+(?:\+[A-Z][a-z]+)?", scripts):
            raise ValueError("Invalid script: " + scripts)
    if len({row[0] for row in models}) != len(models) or set(row[0] for row in models) != (
        AUTO_MODELS | {key for row in langs for key in row[1].split("+")}
    ):
        raise ValueError("OCR model lock does not match the language roster")
    for key, digest, size, output_digest in models:
        if not re.fullmatch(r"(?:script/)?[a-zA-Z_]+", key) or not re.fullmatch(r"[0-9a-f]{64}", digest) or not size.isdecimal() or not re.fullmatch(r"[0-9a-f]{64}", output_digest):
            raise ValueError("Invalid model entry: " + key)
    return langs, models


def strip_script_dictionary(data):
    """Remove only LSTM word-dawg (entry 19); keep the recognizer/charset."""
    n = struct.unpack_from("<I", data)[0]
    if n != 24:
        raise ValueError("Unexpected Tesseract component count")
    offsets = struct.unpack_from(f"<{n}q", data, 4)
    present = [v for v in offsets if v != -1]
    if present != sorted(set(present)) or present[0] != 4 + 8*n or present[-1] >= len(data):
        raise ValueError("Unexpected Tesseract component offsets")
    if offsets[19] == -1 or any(offsets[i] == -1 for i in (17, 21, 22)):
        raise ValueError("Missing expected Tesseract component")
    begin = offsets[19]
    end = min((v for v in present if v > begin), default=len(data))
    table = [-1 if i == 19 else v - (end - begin) if v >= end else v for i, v in enumerate(offsets)]
    return struct.pack(f"<I{n}q", n, *table) + data[4 + 8*n:begin] + data[end:]
