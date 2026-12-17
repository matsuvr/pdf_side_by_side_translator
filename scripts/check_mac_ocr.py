"""Exercise the signed Mac app's actual OCR worker using the scanned PDF fixture."""
import argparse
import os
from pathlib import Path
import socket
import struct
import subprocess

from common import EXE, OUTPUT, PRODUCT, ROOT
from mac_store import ARCHIVE


def check_page(exe, page, marker):
    # P15 contains a single image per page. Keep Poppler's grayscale pixels in memory.
    pgm = subprocess.check_output([
        "pdftoppm", "-singlefile", "-gray", "-scale-to", "1500", "-f", str(page),
        ROOT / "tests/fixtures/P15-scanned-text.pdf",
    ])
    magic, shape, depth, pixels = pgm.split(b"\n", 3)
    width, height = map(int, shape.split())
    if magic != b"P5" or depth != b"255" or len(pixels) != width * height:
        raise ValueError("Unexpected pdftoppm output")

    # Mirror the reader's private, inherited socket protocol, including automatic language.
    parent, child = socket.socketpair()
    with parent, child:
        parent.settimeout(60)
        pid = os.posix_spawn(exe, [str(exe), "--internal-ocr-worker", "socket"], os.environ,
                             file_actions=[(os.POSIX_SPAWN_DUP2, child.fileno(), 3)])
        child.close()
        try:
            parent.sendall(struct.pack("<4i", width, height, 200, -1) + pixels)
            with parent.makefile("rb") as pipe:
                size = struct.unpack("<6i", pipe.read(24))[-1]
                if not 0 < size <= 1_000_000:
                    raise ValueError(f"Invalid OCR reply size: {size}")
                text = pipe.read(size)
        finally:
            parent.close()
            status = os.waitpid(pid, 0)[1]
        if status or len(text) != size or marker not in text:
            raise RuntimeError(f"Archived OCR failed on page {page}, status {status}")
        print(f"Page {page} matched {marker.decode()!r} and OCR worker exited normally.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", nargs="?", type=Path, default=OUTPUT / ARCHIVE)
    archive = parser.parse_args().archive.resolve()
    exe = archive / "Products/Applications" / (PRODUCT + ".app") / "Contents/MacOS" / EXE
    check_page(exe, 1, b"3 sensors")
    check_page(exe, 2, b"12 samples")
