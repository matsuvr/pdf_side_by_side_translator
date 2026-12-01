use super::{
    document::{Document, OpenError},
    session::{Phase, Reader, View},
};
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}
fn open(name: &str) -> Document {
    Document::open(&fixtures().join(name), "").ok().unwrap()
}
#[test]
fn comments_follow_the_cropped_rotated_page_and_keep_separate_anchors() {
    let doc = open("P16-comments.pdf");
    let rect = |x, y, width, height| crate::PdfRect {
        x,
        y,
        width,
        height,
    };
    for (page, point, lines) in [
        (
            0,
            rect(36., 80., 0., 0.),
            [rect(36., 108., 215., 15.), rect(36., 128., 171., 15.)],
        ),
        (
            1,
            rect(600., 36., 0., 0.),
            [rect(557., 36., 15., 215.), rect(537., 36., 15., 171.)],
        ),
    ] {
        let comments = doc.comments(page).unwrap();
        assert_eq!(
            comments.iter().map(|c| &*c.source).collect::<Vec<_>>(),
            [
                "Check the title.",
                "Compare both sensors.",
                "Check the units."
            ]
        );
        assert_eq!(&*comments[0].rects, &[point]);
        assert_eq!(&*comments[1].rects, &lines);
        assert_eq!(comments[2].rects, comments[1].rects);
        assert!(!doc.text(page).unwrap().contains("Check the title."));
    }
    assert!(doc.comments(2).unwrap().is_empty());
}

#[test]
fn pdf_reading_order() {
    for name in ["pdf-ground-truth.json", "unicode-ground-truth.json"] {
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(fixtures().join(name)).unwrap()).unwrap();
        for (file, expected) in manifest.as_object().unwrap() {
            if !file.ends_with(".pdf") {
                continue;
            }
            let doc = open(file);
            if let Some(n) = expected["page_count"].as_u64() {
                assert_eq!(doc.count(), n as usize, "{file}");
            }
            for page in 0..doc.count() {
                let text = doc.text(page).unwrap();
                let markers = expected["ordered_markers"]
                    .as_array()
                    .or_else(|| expected["reading_order"][page].as_array());
                let mut rest = text.as_str();
                for marker in markers.into_iter().flatten() {
                    let m = marker.as_str().unwrap();
                    rest = rest
                        .split_once(m)
                        .unwrap_or_else(|| panic!("{file} page {page}, missing {m} in {text:?}"))
                        .1;
                }
                for m in expected["contains"].as_array().into_iter().flatten() {
                    assert!(text.contains(m.as_str().unwrap()), "{file} {text:?}");
                }
                for m in expected["excludes"].as_array().into_iter().flatten() {
                    assert!(!text.contains(m.as_str().unwrap()), "{file} {text:?}");
                }
                if expected["no_text_pages"]
                    .as_array()
                    .is_some_and(|pages| pages.iter().any(|x| x.as_u64() == Some(page as u64)))
                {
                    assert!(text.is_empty());
                }
                if expected["same_text_as_first_page"] == true {
                    assert_eq!(text, doc.text(0).unwrap(), "{file} page {page}");
                }
            }
        }
    }
}
#[test]
fn protected_pdf_and_rendering() {
    let path = fixtures().join("P11-password.pdf");
    assert!(matches!(
        Document::open(&path, "wrong"),
        Err(OpenError::Password)
    ));
    let doc = Document::open(&path, "reader-fixture").ok().unwrap();
    assert!(doc.text(0).unwrap().contains("11 samples"));
    let image = doc.image(0).unwrap();
    assert!(image.png().unwrap().starts_with(b"\x89PNG") && image.width > 0 && image.height > 0);
    assert!(image.rgba.as_chunks::<4>().0.iter().any(|p| p[0] < 80));
    let japanese = open("P06-japanese-fallback.pdf").image(0).unwrap();
    assert!(
        japanese
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] < 80)
            .count()
            > 500,
        "Japanese substitute glyphs were not painted"
    );
}

#[test]
#[ignore = "requires the native offline text recognizer"]
fn native_image_reading() {
    let page = open("P01-simple.pdf").image(0).unwrap();
    let outcome = crate::ocr::recognize(&page, "", 0, false, || false).unwrap();
    assert!(outcome.text.contains("3 sensors"), "{}", outcome.text);
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn native_ocr_identifies_english_from_scanned_text() {
    let doc = open("P15-scanned-text.pdf");
    for index in 0..doc.count() {
        assert!(doc.text(index).unwrap().is_empty());
        let page = doc.image(index).unwrap();
        let outcome = crate::ocr::recognize(&page, "", 0, false, || false).unwrap();
        assert_eq!(outcome.language, "en", "{}", outcome.text);
        assert!(!outcome.candidates.is_empty(), "missing OCR candidates");
        let marker = ["3 sensors", "12 samples"][index];
        assert!(outcome.text.contains(marker), "{}", outcome.text);
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn native_ocr_loads_chinese_and_english_from_bundled_models() {
    let page = open("P15-scanned-text.pdf").image(0).unwrap();
    let outcome = crate::ocr::recognize(&page, "zh-hans", 0, false, || false).unwrap();
    assert_eq!(outcome.language, "zh-hans");
    assert!(outcome.text.contains("3 sensors"), "{}", outcome.text);
}

fn wait(reader: &Reader, done: impl Fn(&View) -> bool) -> View {
    let start = Instant::now();
    loop {
        if let Some(v) = reader.view(u64::MAX)
            && done(&v)
        {
            return v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "reader timed out"
        );
        thread::sleep(Duration::from_millis(20));
    }
}
#[test]
fn current_page_survives_failed_model_and_document_replacement() {
    let reader = Reader::new(fixtures().join("missing-model")).unwrap();
    reader.open(fixtures().join("P01-simple.pdf"), String::new());
    wait(&reader, |v| v.count == 3);
    reader.page(2);
    reader.page(1);
    reader.page(2);
    let state = wait(&reader, |v| v.phase == Phase::Error);
    assert!(
        state.page == 2
            && !state.png.is_empty()
            && state.source.contains("12 samples")
            && state.translation.is_empty()
    );
    reader.open(fixtures().join("P11-password.pdf"), String::new());
    let locked = wait(&reader, |v| v.phase == Phase::Password);
    assert!(locked.source.is_empty() && locked.png.is_empty() && locked.count == 0);
    reader.open(fixtures().join("P04-crop.pdf"), String::new());
    let fresh = wait(&reader, |v| v.phase == Phase::Error);
    assert!(fresh.source.contains("crop box") && fresh.translation.is_empty());
}
#[test]
#[ignore = "requires the bundled platform model in PDF_READER_TEST_MODEL"]
fn real_translation_and_navigation() {
    let model = std::env::var_os("PDF_READER_TEST_MODEL").expect("set PDF_READER_TEST_MODEL");
    let reader = Reader::new(model.into()).unwrap();
    reader.open(fixtures().join("P01-simple.pdf"), String::new());
    let finish = |v: &View| matches!(v.phase, Phase::Ready | Phase::Error);
    let progress = wait(&reader, |v| finish(v) || !v.translation.is_empty());
    assert_eq!(progress.phase, Phase::Translating, "{}", progress.message);
    let first = wait(&reader, finish);
    assert_eq!(first.phase, Phase::Ready, "{}", first.message);
    #[cfg(target_os = "macos")]
    assert!(
        reader
            .diagnostics("macOS")
            .lines()
            .any(|line| line == "Backend: Metal")
    );
    assert!(first.translation.starts_with(progress.translation.as_ref()));
    assert!(
        first.translation.contains('3')
            && first
                .translation
                .chars()
                .any(|c| ('ぁ'..='ヿ').contains(&c)),
        "{}",
        first.translation
    );
    reader.page(2);
    let second = wait(&reader, finish);
    assert_eq!(second.phase, Phase::Ready, "{}", second.message);
    assert!(second.translation.contains("12"));
    reader.page(1);
    let again = wait(&reader, finish);
    assert!(
        std::sync::Arc::ptr_eq(&first.translation, &again.translation),
        "cache miss"
    );
    reader.translation_options(false, false);
    reader.page(2);
    assert!(
        wait(&reader, |v| v.phase == Phase::Paused)
            .translation
            .is_empty()
    );
    reader.translation_options(true, false);
    assert!(std::sync::Arc::ptr_eq(
        &second.translation,
        &wait(&reader, finish).translation
    ));
    reader.translation_options(true, true);
    let easy = wait(&reader, finish);
    assert_eq!(easy.phase, Phase::Ready, "{}", easy.message);
    assert!(easy.translation.contains("12"), "{}", easy.translation);
    reader.translation_options(true, false);
    assert!(std::sync::Arc::ptr_eq(
        &second.translation,
        &wait(&reader, finish).translation
    ));
    reader.close();
    let closed = reader.view(u64::MAX).unwrap();
    assert_eq!(closed.phase, Phase::Idle);
    assert!(closed.page == 0 && closed.translation.is_empty());
}

#[test]
fn layout_selection_search_and_high_res_tile_rendering() {
    let doc = open("P01-simple.pdf");
    let layout = doc.layout(0).unwrap();
    assert!(!layout.pieces.is_empty(), "expected glyph bounding boxes");
    let first = &layout.pieces[0];
    let hit = layout.hit_test(
        first.rect.x + first.rect.width * 0.1,
        first.rect.y + first.rect.height * 0.5,
        true,
    );
    assert!(hit.is_some(), "hit_test near glyph should succeed");
    assert!(
        layout.hit_test(-100.0, -100.0, true).is_none(),
        "hit_test far from text should return None when require_near=true"
    );

    let (m_start, m_end) = layout.find_in_page("sensors", 0, false, false).unwrap();
    assert_eq!(layout.selection_text(m_start, m_end), "sensors");
    let rects = layout.selection_rects(m_start, m_end);
    assert!(
        !rects.is_empty(),
        "expected highlight rects for search match"
    );
    assert!(layout.find_in_page("SENSORS", 0, false, true).is_none());
    assert!(layout.find_in_page("SENSORS", 0, false, false).is_some());

    let tile = doc.render_tile(0, 12.0, 40.0, 40.0, 180.0, 120.0).unwrap();
    assert!(tile.png.starts_with(b"\x89PNG"));
    assert!(tile.width > 0.0 && tile.height > 0.0);
}

#[test]
fn viewport_region_uses_pdf_coordinates_for_all_four_turns() {
    // The fixture's blue image begins at (100, 92) in top-left page coordinates.
    let document = open("P08-image.pdf");
    let renderer = document.renderer();
    let region = crate::PdfRect {
        x: 80.,
        y: 72.,
        width: 100.,
        height: 80.,
    };
    for (angle, width, height, outside, inside) in [
        (0, 200, 160, (10, 10), (80, 60)),
        (90, 160, 200, (149, 10), (99, 80)),
        (180, 200, 160, (189, 149), (119, 99)),
        (270, 160, 200, (10, 189), (60, 119)),
    ] {
        let frame = renderer.render(0, region, 2., angle).unwrap();
        assert_eq!((frame.width, frame.height), (width, height));
        let pixel = |(x, y): (u32, u32)| {
            let i = ((y * width + x) * 4) as usize;
            &frame.rgba[i..i + 4]
        };
        assert_eq!(pixel(outside), [255; 4], "{angle}");
        assert_eq!(pixel(inside), [28, 82, 160, 255], "{angle}");
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn ocr_catalog_has_53_languages_and_respects_cancellation() {
    let tsv = crate::ocr::languages_tsv();
    let lines: Vec<_> = tsv.lines().collect();
    assert_eq!(lines.len(), 53, "expected 53 OCR languages");
    assert!(lines.iter().any(|l| l.starts_with("ja\t")));
    assert!(lines.iter().any(|l| l.starts_with("en\t")));

    let page = open("P15-scanned-text.pdf").image(0).unwrap();
    let res = crate::ocr::recognize(&page, "", 0, false, || true);
    assert!(matches!(res, Err(crate::ocr::OcrError::Cancelled)));
}
