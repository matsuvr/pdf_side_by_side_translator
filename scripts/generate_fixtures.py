#!/usr/bin/env python3
"""Create small original PDF fixtures without downloading document content.

The expected text/order is authored here, independently from the layout engine.
More demanding geometry fixtures are added as their adapters are implemented.
"""
import json
from pathlib import Path

from common import ROOT
from pdf_fixture_writer import objects_pdf, stream


def write_pdf(path, pages, attributes=None, image=False, page_size=(612, 792)):
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>", b"",
               b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    if image:
        objects.append(b"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length 3 >>\nstream\n\x1c\x52\xa0\nendstream")
    kids = []
    for index, page in enumerate(pages):
        page_id, stream_id = len(objects) + 1, len(objects) + 2
        kids.append(str(page_id) + " 0 R")
        commands = []
        if image: commands.append("q 400 0 0 300 100 400 cm /Im0 Do Q")
        for x, y, size, text in page:
            escaped = text.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")
            commands.append(f"BT /F1 {size} Tf {x} {y} Td ({escaped}) Tj ET")
        stream = ("\n".join(commands) + "\n").encode("ascii")
        extra = attributes[index] if attributes else ""
        xobject = "/XObject << /Im0 4 0 R >>" if image else ""
        objects.append(f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_size[0]} {page_size[1]}] {extra} /Resources << /Font << /F1 3 0 R >> {xobject} >> /Contents {stream_id} 0 R >>".encode())
        objects.append(f"<< /Length {len(stream)} >>\nstream\n".encode() + stream + b"endstream")
    objects[1] = f"<< /Type /Pages /Count {len(kids)} /Kids [{' '.join(kids)}] >>".encode()
    data = bytearray(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n")
    offsets = [0]
    for index, obj in enumerate(objects, 1):
        offsets.append(len(data))
        data.extend(f"{index} 0 obj\n".encode() + obj + b"\nendobj\n")
    xref = len(data)
    data.extend(f"xref\n0 {len(offsets)}\n0000000000 65535 f \n".encode())
    for offset in offsets[1:]: data.extend(f"{offset:010d} 00000 n \n".encode())
    data.extend(f"trailer\n<< /Size {len(offsets)} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode())
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


def write_transformed_text_pdf(path):
    # Identical painted text with different font sizes and effective matrices.
    # Large Tf values scaled down by Tm/cm/Form are common in exported PDFs.
    lines = [(48, 736, 20, "Transformed text"),
             (48, 696, 12, "The device has 3 sensors. It does not use the network."),
             (48, 680, 12, "The source document remains unchanged."),
             (48, 640, 12, "A second paragraph follows the first."),
             (48, 624, 12, "Visible hyphens, such as re-enter, must be preserved."),
             (48, 570, 11, "LEFT first line."), (330, 570, 11, "RIGHT first line."),
             (48, 554, 11, "LEFT second line."), (330, 554, 11, "RIGHT second line.")]
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>", b"",
               b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    kids = []
    for mode in ("plain", "text", "page", "form", "nested"):
        for rotation in (0, 90, 180, 270):
            page_id = len(objects) + 1
            kids.append(f"{page_id} 0 R")
            objects.extend([b"", b""])
            commands = []
            for x, y, size, text in lines:
                escaped = text.replace("(", "\\(").replace(")", "\\)")
                font_size = size if mode == "plain" else size * 20
                scale = 0.05 if mode == "text" else 0.1 if mode == "nested" else 1
                position_scale = 20 if mode in ("page", "form") else 2 if mode == "nested" else 1
                commands.append(f"BT /F1 {font_size} Tf {scale} 0 0 {scale} "
                                f"{x * position_scale} {y * position_scale} Tm ({escaped}) Tj ET")
            content = "\n".join(commands).encode("ascii")
            resources = "/Font << /F1 3 0 R >>"
            if mode == "page":
                content = b"q 0.05 0 0 0.05 0 0 cm\n" + content + b"\nQ"
            if mode in ("form", "nested"):
                scale = 0.05 if mode == "form" else 0.5
                form_id = len(objects) + 1
                objects.append(stream(content, f"/Type /XObject /Subtype /Form /BBox [0 0 12240 15840] "
                    f"/Matrix [{scale} 0 0 {scale} 0 0] /Resources << {resources} >> ".encode()))
                resources += f" /XObject << /TextForm {form_id} 0 R >>"
                content = b"/TextForm Do"
            objects[page_id - 1] = (f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
                f"/Rotate {rotation} /Resources << {resources} >> /Contents {page_id + 1} 0 R >>").encode()
            objects[page_id] = stream(content)
    objects[1] = f"<< /Type /Pages /Count {len(kids)} /Kids [{' '.join(kids)}] >>".encode()
    objects_pdf(path, objects)
    return [line[3] for line in lines[:5]] + [lines[i][3] for i in (5, 7, 6, 8)]


def write_comments_pdf(path):
    # Give the rotated page its own annotations at the same user-space coordinates.
    page = (b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /CropBox [40 60 560 740] "
            b"/Resources << /Font << /F1 6 0 R >> >> /Contents 7 0 R ")
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Count 3 /Kids [3 0 R 4 0 R 5 0 R] >>",
        b"", b"", page + b">>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        stream(b"BT /F1 18 Tf 76 660 Td (Sensor readings) Tj 0 -40 Td /F1 12 Tf "
               b"(The first sensor measures temperature.) Tj 0 -20 Td (The second measures pressure.) Tj ET"),
    ]
    for page_id, rotation in [(3, 0), (4, 90)]:
        note = len(objects) + 1
        refs = " ".join(f"{n} 0 R" for n in range(note, note + 5))
        objects[page_id - 1] = page + f"/Rotate {rotation} /Annots [{refs}] >>".encode()
        objects.extend([
            b"<< /Type /Annot /Subtype /Text /Rect [70 654 82 666] /Contents (Check the title.) "
            + f"/Popup {note + 2} 0 R >>".encode(),
            b"<< /Type /Annot /Subtype /Highlight /Rect [75 597 295 633] "
            b"/QuadPoints [76 632 291 632 76 617 291 617 76 612 247 612 76 597 247 597] "
            b"/Contents <FEFF" + "Compare both sensors.".encode("utf-16-be").hex().encode() + b"> >>",
            f"<< /Type /Annot /Subtype /Popup /Parent {note} 0 R ".encode()
            + b"/Rect [260 400 480 660] /Contents (Duplicate popup) >>",
            b"<< /Type /Annot /Subtype /Link /Rect [76 620 291 632] /Contents (Link description) >>",
            f"<< /Type /Annot /Subtype /Text /IRT {note + 1} 0 R ".encode()
            + b"/Rect [400 500 412 512] /RC (<body><p>Check the units.</p></body>) >>",
        ])
    objects_pdf(path, objects)


def main():
    root = ROOT / "tests/fixtures"
    write_comments_pdf(root / "P16-comments.pdf")
    pages = [
        [(48, 736, 22, "Offline PDF Translator"),
         (48, 696, 12, "The device has 3 sensors. It does not use the network."),
         (48, 678, 12, "The source document remains unchanged."),
         (48, 636, 12, "A second paragraph checks paragraph boundaries."),
         (48, 618, 12, "Visible hyphens, such as re-enter, must be preserved.")],
        [(48, 736, 22, "A second page"),
         (48, 696, 12, "Reading and translation refer to the same physical page."),
         (48, 678, 12, "There are 12 samples in the experiment.")],
        [],
    ]
    write_pdf(root / "P01-simple.pdf", pages)
    expected = {"origin": "Original synthetic content, generated by scripts/generate_fixtures.py",
                "P01-simple.pdf": {"page_count": 3,
                    "reading_order": [[line[3] for line in p] for p in pages],
                    "no_text_pages": [2], "media_box": [0, 0, 612, 792]}}
    columns = [
        (48, 746, 20, "Two-column experiment"),
        (48, 700, 11, "LEFT first line stays in this column."),
        (330, 700, 11, "RIGHT first line follows the left."),
        (48, 682, 11, "LEFT second line completes this part."),
        (330, 682, 11, "RIGHT second line completes the page."),
    ]
    write_pdf(root / "P02-columns.pdf", [columns])
    expected["P02-columns.pdf"] = {"ordered_markers": ["Two-column experiment", "LEFT first", "LEFT second", "RIGHT first", "RIGHT second"]}
    mixed = [
        (48, 746, 20, "Mixed columns and full-width content"),
        (48, 700, 11, "TOP LEFT first line belongs together."),
        (330, 700, 11, "TOP RIGHT first line is read next."),
        (48, 682, 11, "TOP LEFT second line ends here."),
        (330, 682, 11, "TOP RIGHT second line ends here."),
        (48, 580, 12, "Figure 1. A shared caption between both sections."),
        (48, 520, 11, "BOTTOM LEFT first line follows the figure."),
        (330, 520, 11, "BOTTOM RIGHT first line is read last."),
        (48, 502, 11, "BOTTOM LEFT second line ends here."),
        (330, 502, 11, "BOTTOM RIGHT second line ends here."),
        (294, 36, 10, "3"),
    ]
    write_pdf(root / "P03-mixed.pdf", [mixed])
    expected["P03-mixed.pdf"] = {"ordered_markers": ["Mixed columns", "TOP LEFT first", "TOP LEFT second", "TOP RIGHT first", "TOP RIGHT second", "Figure 1.", "BOTTOM LEFT first", "BOTTOM LEFT second", "BOTTOM RIGHT first", "BOTTOM RIGHT second"]}
    crop = [(10, 750, 12, "HIDDEN OUTSIDE CROP"), (150, 640, 16, "Visible in the crop box."), (150, 610, 12, "The origin is not zero.")]
    write_pdf(root / "P04-crop.pdf", [crop], ["/CropBox [100 100 500 700]"])
    expected["P04-crop.pdf"] = {"contains": ["Visible in the crop box.", "The origin is not zero."], "excludes": ["HIDDEN"], "crop_box": [100, 100, 500, 700]}
    rotated = [[(48, 700, 12, "Rotation checks preserve the first line."), (48, 680, 12, "The second line follows.")] for _ in range(4)]
    write_pdf(root / "P05-rotation.pdf", rotated, [f"/Rotate {r}" for r in (0, 90, 180, 270)])
    expected["P05-rotation.pdf"] = {"page_count": 4, "rotations": [0, 90, 180, 270], "ordered_markers": ["Rotation checks", "The second line"]}
    structured = [
        (48, 736, 18, "Structured scientific content"),
        (48, 690, 12, "The following equation is kept as source text."),
        (180, 640, 16, "E = mc2"),
        (48, 570, 12, "Figure 1. A fixed measurement layout."),
        (48, 500, 11, "Condition"), (230, 500, 11, "N"), (410, 500, 11, "Score"),
        (48, 480, 11, "Control"), (230, 480, 11, "12"), (410, 480, 11, "0.75"),
        (48, 460, 11, "Trial"), (230, 460, 11, "24"), (410, 460, 11, "0.92"),
        (48, 380, 12, "The caption is translated; cells remain separate."),
    ]
    write_pdf(root / "P07-structured.pdf", [structured])
    expected["P07-structured.pdf"] = {"ordered_markers": ["Structured scientific", "following equation", "E = mc2", "Figure 1.", "Condition", "Control", "Trial", "The caption"], "block_kinds": {"E = mc2": 3, "Figure 1.": 2, "Condition": 4}}
    write_pdf(root / "P08-image.pdf", [[]], image=True)
    expected["P08-image.pdf"] = {"page_count": 1, "no_text_pages": [0]}
    transformed = write_transformed_text_pdf(root / "P13-text-transforms.pdf")
    expected["P13-text-transforms.pdf"] = {"page_count": 20, "ordered_markers": transformed,
                                         "same_text_as_first_page": True}
    # Each painted Roman glyph cluster is tagged with its logical text.
    # The Arabic word on the right is read first; the clipped line is invisible.
    content = b"""BT /F1 16 Tf 48 720 Td /Span <</ActualText <FEFF53E3>>> BDC (mouth) Tj EMC ET
BT /F1 16 Tf 48 680 Td /Span <</ActualText <FEFF0628064A062A>>> BDC (abc) Tj EMC
( ) Tj /Span <</ActualText <FEFF062806270628>>> BDC (def) Tj EMC ET
q 20 20 40 40 re W n BT /F1 16 Tf 48 600 Td (HIDDEN) Tj ET Q"""
    objects_pdf(root / "P14-logical-text.pdf", [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>",
        stream(content), b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"])
    expected["P14-logical-text.pdf"] = {"contains": ["口", "باب بيت"], "excludes": ["mouth", "abc", "HIDDEN"]}
    (root / "pdf-ground-truth.json").write_text(json.dumps(expected, indent=2) + "\n")


if __name__ == "__main__":
    main()
