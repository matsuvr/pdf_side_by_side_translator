// Compile the reader's actual request, cache and publication code against
// deterministic PDF, OCR and model inputs. The C ABI replay uses the native
// providers; here we can force failures and a raster above the cache budget.
mod session {
    include!("../src/session.rs");

    #[test]
    fn skips_only_the_looping_source_and_preserves_the_following_sentence() {
        let line = "1641年の　ヴェネツィアの\n";
        let mut calls = Vec::new();
        let translation = translate_with_recovery(
            "First. Stuck. Last.",
            || false,
            |part, stop, emit| {
                calls.push(part.to_string());
                if part.contains("Stuck.") {
                    for _ in 0..10 {
                        for piece in ["1641年の　", "ヴェネツィアの", "\n"] {
                            if stop() {
                                return Err("cancelled".into());
                            }
                            emit(piece);
                        }
                    }
                    panic!("loop never interrupted");
                }
                let text = if part == "First." {
                    "最初。"
                } else {
                    "最後。"
                };
                emit(text);
                Ok(text.into())
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(
            translation,
            "最初。\n〔反復のため、この箇所の訳を省略〕\n最後。"
        );
        assert_eq!(calls.iter().filter(|p| p.as_str() == "First.").count(), 1);
        assert!(!repeating_suffix(&line.repeat(3)));
        assert!(!repeating_suffix(&"…".repeat(100)));
        assert!(!repeating_suffix("第一章　125\n第二章　126\n第三章　127"));
    }

    #[test]
    fn unpunctuated_pages_still_get_local_recovery() {
        let source = "東西南北".repeat(200);
        let mid = recovery_split(&source).unwrap();
        assert!(source.is_char_boundary(mid));
        assert_eq!(source[..mid].chars().count(), 400);
        assert!(recovery_split("一行だけの項目").is_none());
    }

    #[test]
    fn user_cancel_during_a_loop_never_retries_or_returns_partial_success() {
        let cancelled = std::cell::Cell::new(false);
        let result = translate_with_recovery(
            "First. Second.",
            || cancelled.get(),
            |_, _, emit| {
                emit(&"同じ一行です。\n".repeat(8));
                cancelled.set(true);
                Err("cancelled".into())
            },
            |_| {},
        );
        assert_eq!(result.unwrap_err().reason, "cancelled");
    }

    #[test]
    fn delayed_reply_after_revisiting_same_page() {
        let (tx, requests) = mpsc::channel();
        let reader = Reader {
            shared: Arc::new(Shared {
                generation: AtomicU64::new(0),
                tile_generation: AtomicU64::new(0),
                use_ocr_worker: AtomicBool::new(false),
                state: Mutex::new(State {
                    view: View {
                        page: 1,
                        count: 2,
                        ..View::default()
                    },
                    ..State::default()
                }),
            }),
            tx: Some(tx),
            workers: Vec::new(),
        };
        reader.page(2);
        let old = requests.try_recv().unwrap().id;
        reader.page(1);
        reader.page(2);
        let revision = reader.view(u64::MAX).unwrap().revision;
        reader.shared.update(old, |v| {
            v.translation = "stale".into();
            v.phase = Phase::Ready;
        });
        reader.shared.fail(old, "stale error".into());
        assert!(reader.view(revision).is_none());
    }

    #[test]
    fn search_miss_during_translation_accepts_the_original_reply() {
        let (tx, requests) = mpsc::channel();
        let (tasks, translations) = mpsc::channel();
        let shared = Arc::new(Shared::default());
        let pdf = shared.clone();
        let reader = Reader {
            shared,
            tx: Some(tx),
            workers: vec![thread::spawn(move || pdf_loop(pdf, requests, tasks))],
        };
        reader.open("search".into(), String::new());
        let task = translations
            .recv_timeout(super::Duration::from_secs(10))
            .unwrap();
        let before = reader.view(u64::MAX).unwrap();
        assert_eq!(before.phase, Phase::Translating);
        reader.find("absent query".into());
        reader.shared.update(task.id, |v| {
            v.phase = Phase::Ready;
            v.translation = "completed".into();
        });
        let after = super::settled(&reader);
        assert_eq!(after.phase, Phase::Ready);
        assert_eq!(after.image_id, before.image_id);
        assert_eq!(after.source, task.source);
        assert_eq!(&*after.translation, "completed");
        assert!(after.message.contains("一致する本文がありません"));
        assert!(translations.try_recv().is_err());
    }

    #[test]
    fn translation_cache_evicts_least_recently_used_at_real_entry_limit() {
        let mut cache = Cache::new();
        let key = |i: u32| -> [u8; 32] { Sha256::digest(i.to_le_bytes()).into() };
        for i in 0..4096 {
            cache.insert(key(i), "cached".into());
        }
        assert_eq!(cache.get(&key(0)).as_deref(), Some("cached"));
        cache.insert(key(4096), "new".into());
        assert!(cache.get(&key(1)).is_none());
        assert_eq!(cache.get(&key(0)).as_deref(), Some("cached"));
        assert_eq!(cache.get(&key(4096)).as_deref(), Some("new"));
        assert_eq!(cache.values.len(), 4096);
    }
}

mod document {
    pub use pdf_reader::PdfComment;
    use std::{
        path::Path,
        sync::Arc,
        sync::atomic::{AtomicUsize, Ordering},
    };

    pub const SOURCE_LIMIT: usize = 256 * 1024;
    pub static SMALL_PAGE_RENDERS: AtomicUsize = AtomicUsize::new(0);
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct PdfRect {
        pub x: f64,
        pub y: f64,
        pub width: f64,
        pub height: f64,
    }
    #[derive(Clone, Debug)]
    pub struct TextPiece {
        pub byte_start: usize,
        pub byte_end: usize,
        pub rect: PdfRect,
    }
    #[derive(Clone, Default)]
    pub struct PageLayout {
        pub text: Arc<str>,
        pub pieces: Vec<TextPiece>,
    }
    impl PageLayout {
        pub fn hit_test(&self, _x: f64, _y: f64, _require_near: bool) -> Option<usize> {
            None
        }
        pub fn selection_text(&self, a: usize, b: usize) -> String {
            let lo = a.min(b).min(self.text.len());
            let hi = a.max(b).min(self.text.len());
            self.text[lo..hi].to_owned()
        }
        pub fn selection_rects(&self, a: usize, b: usize) -> Vec<PdfRect> {
            if a == b {
                return Vec::new();
            }
            vec![PdfRect {
                x: 10.0 + a as f64,
                y: 20.0,
                width: 40.0,
                height: 12.0,
            }]
        }
        pub fn find_in_page(
            &self,
            query: &str,
            cursor: usize,
            backwards: bool,
            match_case: bool,
        ) -> Option<(usize, usize)> {
            if query.is_empty() || self.text.is_empty() {
                return None;
            }
            let hay = if match_case {
                self.text.to_string()
            } else {
                self.text.to_lowercase()
            };
            let needle = if match_case {
                query.to_owned()
            } else {
                query.to_lowercase()
            };
            let pos = if backwards {
                hay[..cursor.min(hay.len())].rfind(&needle)?
            } else {
                let start = cursor.min(hay.len());
                start + hay[start..].find(&needle)?
            };
            Some((pos, pos + needle.len()))
        }
    }
    pub struct RenderedTile {
        pub png: Arc<[u8]>,
        pub x: f64,
        pub y: f64,
        pub width: f64,
        pub height: f64,
    }
    pub struct Document(String);
    pub struct Image {
        pub png: Arc<[u8]>,
    }
    impl Image {
        pub fn png(&self) -> Result<Arc<[u8]>, String> {
            Ok(self.png.clone())
        }
    }
    pub enum OpenError {
        Password,
        Message(String),
    }

    impl Document {
        pub fn comments(&self, page: usize) -> Result<Vec<PdfComment>, String> {
            Ok(if self.0 == "comments" && page == 0 {
                ["First note", "Second note"]
                    .map(|s| PdfComment {
                        source: s.into(),
                        rects: Arc::default(),
                    })
                    .to_vec()
            } else {
                Vec::new()
            })
        }
        pub fn open(path: &Path, _: &str) -> Result<Self, OpenError> {
            match path.to_str() {
                Some(
                    name @ ("damaged" | "blank" | "replacement-marks" | "oversize" | "search"
                    | "multi-match" | "und-doc" | "viewport" | "comments"),
                ) => Ok(Self(name.to_owned())),
                Some("locked") => Err(OpenError::Password),
                _ => Err(OpenError::Message("unknown test document".into())),
            }
        }
        pub fn count(&self) -> usize {
            if matches!(
                self.0.as_str(),
                "damaged" | "oversize" | "multi-match" | "viewport" | "comments"
            ) {
                2
            } else {
                1
            }
        }
        pub fn page_size(&self, _: usize) -> Result<(f64, f64), String> {
            Ok((612., 792.))
        }
        pub fn image(&self, page: usize) -> Result<Image, String> {
            if self.0 == "viewport" {
                return Err("embedded text should not need a raster".into());
            }
            let size = match (self.0.as_str(), page) {
                ("oversize", 0) => {
                    SMALL_PAGE_RENDERS.fetch_add(1, Ordering::SeqCst);
                    1
                }
                ("oversize", 1) => 24 * 1024 * 1024 + 1,
                _ => 1,
            };
            let marker = if self.0 == "und-doc" { 99u8 } else { 0u8 };
            Ok(Image {
                png: vec![marker; size].into(),
            })
        }
        pub fn render_tile(
            &self,
            _: usize,
            _: f64,
            x: f64,
            y: f64,
            width: f64,
            height: f64,
        ) -> Result<RenderedTile, String> {
            Ok(RenderedTile {
                png: vec![1, 2, 3].into(),
                x,
                y,
                width,
                height,
            })
        }
        pub fn layout(&self, page: usize) -> Result<PageLayout, String> {
            let text = match self.0.as_str() {
                "damaged" if page == 0 => "Readable embedded text \u{fffd}".to_owned(),
                "blank" | "comments" if page == 0 => String::new(),
                "replacement-marks" => " \u{fffd}\n\u{fffd} ".to_owned(),
                "multi-match" if page == 0 => "alpha beta alpha gamma".to_owned(),
                "multi-match" => "second alpha page".to_owned(),
                _ => format!("PDF page {page}"),
            };
            Ok(PageLayout {
                text: text.into(),
                pieces: Vec::new(),
            })
        }
    }
}

mod ocr {
    #[derive(Clone, Debug, Default)]
    pub struct OcrOutcome {
        pub text: String,
        pub language: String,
        pub candidates: String,
        pub script_detected: bool,
    }
    #[derive(Debug)]
    pub enum OcrError {
        Cancelled,
        Message(String),
    }
    pub fn recognize(
        image: &super::document::Image,
        language: &str,
        rotation: u16,
        _: bool,
        _: impl Fn() -> bool,
    ) -> Result<OcrOutcome, OcrError> {
        if language.is_empty() && image.png.first() == Some(&99) {
            return Ok(OcrOutcome {
                text: "ambiguous".into(),
                language: "und".into(),
                candidates: "en,de,nl".into(),
                script_detected: true,
            });
        }
        if language.is_empty() {
            return Err(OcrError::Message("test OCR failure".into()));
        }
        Ok(OcrOutcome {
            text: if rotation == 0 {
                format!("OCR text in {language}")
            } else {
                format!("OCR text in {language} rot{rotation}")
            },
            language: language.to_owned(),
            candidates: "en,fr".into(),
            script_detected: true,
        })
    }
}

mod engine {
    use std::path::Path;
    #[derive(Clone)]
    pub struct ModelInfo {
        pub backend: &'static str,
        pub context: u32,
        pub threads: u32,
        pub digest: [u8; 32],
    }
    pub struct Translator {
        info: ModelInfo,
        fail_mid_stream: bool,
    }
    impl Translator {
        pub fn open(path: &Path) -> Result<Self, String> {
            if path.ends_with("bad-model") {
                Err("invalid model".into())
            } else {
                let mut digest = [0u8; 32];
                for (i, b) in path.to_string_lossy().as_bytes().iter().take(32).enumerate() {
                    digest[i] = *b;
                }
                Ok(Self {
                    info: ModelInfo {
                        backend: "CPU",
                        context: 32768,
                        threads: 4,
                        digest,
                    },
                    fail_mid_stream: path.ends_with("limit-model"),
                })
            }
        }
        pub fn info(&self) -> &ModelInfo {
            &self.info
        }
        pub fn translate(
            &mut self,
            source: &str,
            easy: bool,
            _: impl Fn() -> bool,
            mut emit: impl FnMut(&str),
        ) -> Result<String, String> {
            if self.fail_mid_stream {
                emit("途中までの訳文");
                return Err("ページの翻訳が生成上限に達しました。".into());
            }
            let style = if easy { "やさしい訳" } else { "訳" };
            Ok(format!("{style}({source})"))
        }
    }
}

use session::{PagePosition, Phase, Reader, View};
use std::time::{Duration, Instant};

fn settled(reader: &Reader) -> View {
    let start = Instant::now();
    loop {
        if let Some(v) = reader.view(u64::MAX)
            && matches!(
                v.phase,
                Phase::Ready | Phase::Error | Phase::Empty | Phase::Paused
            )
            && v.comments
                .iter()
                .all(|c| matches!(c.phase, Phase::Ready | Phase::Paused | Phase::Error))
        {
            return v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "reader did not settle"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn comment_only_translation_survives_body_failure_and_obeys_reader_settings() {
    let reader = Reader::new("model".into()).unwrap();
    reader.translation_options(false, false);
    reader.open("comments".into(), String::new());
    let view = settled(&reader);
    assert_eq!(view.phase, Phase::Error); // the blank page has no OCR result
    assert_eq!(view.comments.len(), 2);
    assert!(view.comments.iter().all(|c| c.phase == Phase::Paused));
    reader.translation_options(true, false);
    let view = settled(&reader);
    assert_eq!(&*view.comments[0].translation, "訳(First note)");
    assert_eq!(&*view.comments[1].translation, "訳(Second note)");
    assert!(view.translation.is_empty());
    reader.select_model("bad-model".into());
    assert!(
        settled(&reader)
            .comments
            .iter()
            .all(|c| c.phase == Phase::Error)
    );
    reader.select_model("model".into());
    reader.translation_options(true, true);
    assert_eq!(
        &*settled(&reader).comments[1].translation,
        "やさしい訳(Second note)"
    );
    reader.page(2);
    assert!(settled(&reader).comments.is_empty());
    reader.page(1);
    assert_eq!(
        &*settled(&reader).comments[0].translation,
        "やさしい訳(First note)"
    );
}

#[test]
fn changing_ocr_language_uses_the_matching_source_and_translation() {
    let reader = Reader::new("model".into()).unwrap();
    reader.open("search".into(), String::new());
    let embedded = settled(&reader);
    reader.image_reading(true);
    assert_eq!(settled(&reader).source, embedded.source);

    reader.ocr_language("en-US");
    let english = settled(&reader);
    assert_eq!(&*english.ocr_language, "en-US");
    assert_eq!(&*english.translation, "訳(OCR text in en-US)");
    assert_eq!(english.image_id, embedded.image_id);

    reader.ocr_language("fr-FR");
    let french = settled(&reader);
    assert_eq!(&*french.ocr_language, "fr-FR");
    assert_eq!(&*french.translation, "訳(OCR text in fr-FR)");

    reader.ocr_language("en-US");
    let revisited = settled(&reader);
    assert!(std::sync::Arc::ptr_eq(
        &english.translation,
        &revisited.translation
    ));

    reader.rotation(90);
    let rotated = settled(&reader);
    assert_eq!(&*rotated.translation, "訳(OCR text in en-US rot90)");

    reader.image_reading(false);
    let restored = settled(&reader);
    assert!(restored.ocr_language.is_empty());
    assert!(std::sync::Arc::ptr_eq(
        &embedded.translation,
        &restored.translation
    ));

    reader.image_reading(true);
    assert_eq!(settled(&reader).ocr_language, english.ocr_language);
    reader.ocr_language("");
    assert!(settled(&reader).ocr_language.is_empty());
}

#[test]
fn undetermined_ocr_language_holds_translation_and_reports_candidates() {
    let reader = Reader::new("model".into()).unwrap();
    reader.open("und-doc".into(), String::new());
    assert_eq!(settled(&reader).phase, Phase::Ready);
    reader.image_reading(true);
    let held = settled(&reader);
    assert_eq!(held.phase, Phase::Paused);
    assert!(held.ocr_pending_language);
    assert_eq!(&*held.ocr_language, "und");
    assert_eq!(&*held.ocr_candidates, "en,de,nl");
    assert!(held.translation.is_empty());
    assert!(held.message.contains("言語の自動判定に失敗"));

    reader.ocr_language("de");
    let resolved = settled(&reader);
    assert_eq!(resolved.phase, Phase::Ready);
    assert!(!resolved.ocr_pending_language);
    assert_eq!(&*resolved.translation, "訳(OCR text in de)");
}

#[test]
fn partial_translation_is_preserved_when_generation_fails_mid_stream() {
    let reader = Reader::new("limit-model".into()).unwrap();
    reader.open("search".into(), String::new());
    let failed = settled(&reader);
    assert_eq!(failed.phase, Phase::Error);
    assert!(failed.translation.contains("途中までの訳文"));
    assert!(failed.translation.contains("生成上限"));
    assert!(failed.translation.contains("このページの翻訳は未完了です"));
}

#[test]
fn intra_page_search_steps_through_multiple_matches_and_wraps() {
    let reader = Reader::new("model".into()).unwrap();
    reader.open("multi-match".into(), String::new());
    assert_eq!(settled(&reader).page, 1);

    reader.find_matching("alpha".into(), false, false);
    let h1 = settled(&reader);
    assert_eq!(h1.page, 1);
    assert_eq!(h1.search_rects.len(), 1);
    let x1 = h1.search_rects[0].x;

    reader.find_matching("alpha".into(), false, false);
    let h2 = settled(&reader);
    assert_eq!(h2.page, 1);
    assert_eq!(h2.search_rects.len(), 1);
    assert!(h2.search_rects[0].x > x1);

    reader.find_matching("alpha".into(), false, false);
    let h3 = settled(&reader);
    assert_eq!(h3.page, 2);
    assert_eq!(h3.search_rects.len(), 1);
}

#[test]
fn reading_position_restores_page_and_scroll_in_memory() {
    let reader = Reader::new("model".into()).unwrap();
    reader.open("multi-match".into(), String::new());
    assert_eq!(settled(&reader).page, 1);
    reader.page(2);
    assert_eq!(settled(&reader).page, 2);
    let pos = PagePosition {
        pdf_x: 120.0,
        pdf_y: 340.0,
        has_pdf_anchor: true,
        text_offset: 88.5,
        has_text_anchor: true,
    };
    reader.save_position(2, pos);
    reader.close();
    reader.open("multi-match".into(), String::new());
    let reopened = settled(&reader);
    assert_eq!(reopened.page, 2);
    assert_eq!(reader.get_position(2), Some(pos));
}

#[test]
fn diagnostics_records_timings_and_bounded_events() {
    let reader = Reader::new("model".into()).unwrap();
    reader.open("search".into(), String::new());
    assert_eq!(settled(&reader).phase, Phase::Ready);
    let diag = reader.diagnostics("TestOS");
    assert!(diag.contains("Platform: TestOS"));
    assert!(diag.contains("Backend: CPU"));
    assert!(diag.contains("session-started"));
    assert!(diag.contains("pdf-opened"));
    assert!(diag.contains("model-ready"));
    assert!(diag.contains("page-translated"));
    assert!(!diag.contains("PDF page 0"));
}

#[test]
fn ocr_failure_preserves_readable_extraction() {
    let reader = Reader::new("model".into()).unwrap();
    reader.open("damaged".into(), String::new());
    let v = settled(&reader);
    assert_eq!(&*v.source, "Readable embedded text \u{fffd}");
    assert_eq!(v.phase, Phase::Ready);
    assert_eq!(&*v.translation, "訳(Readable embedded text \u{fffd})");
    assert!(
        !v.message.is_empty(),
        "OCR failure should remain distinguishable"
    );
    reader.find("absent query".into());
    let miss = settled(&reader);
    assert!(miss.message.contains(v.message.as_ref()));
    assert!(miss.message.contains("一致する本文がありません"));
    reader.page(2);
    assert!(settled(&reader).message.is_empty());
    reader.page(1);
    let revisited = settled(&reader);
    assert_eq!(revisited.source, v.source);
    assert_eq!(revisited.message, v.message);
}

#[test]
fn ocr_failure_on_blank_extraction_reports_an_error() {
    let reader = Reader::new("model".into()).unwrap();
    for name in ["blank", "replacement-marks"] {
        reader.open(name.into(), String::new());
        let v = settled(&reader);
        assert_eq!(v.phase, Phase::Error);
        assert!(v.source.is_empty() && v.translation.is_empty() && !v.message.is_empty());
    }
}

#[test]
fn viewport_navigation_publishes_geometry_without_rendering_a_snapshot() {
    let (reader, changes) = Reader::for_viewport("model".into()).unwrap();
    reader.open("viewport".into(), String::new());
    let first = settled(&reader);
    assert!(changes.try_recv().is_ok());
    assert_eq!(first.phase, Phase::Ready);
    assert!(first.png.is_empty() && first.tile_png.is_empty());
    let doc = first.document.as_ref().unwrap();
    reader.page(2);
    let next = reader.view(first.revision).unwrap();
    assert_eq!((next.page, next.page_size), (2, (612., 792.)));
    assert!(std::sync::Arc::ptr_eq(doc, next.document.as_ref().unwrap()));
    assert_eq!(&*settled(&reader).translation, "訳(PDF page 1)");
    reader.open("locked".into(), String::new());
    assert!(reader.view(u64::MAX).unwrap().document.is_none());
}

#[test]
fn oversize_page_preserves_resident_page() {
    use document::SMALL_PAGE_RENDERS;
    use std::sync::atomic::Ordering;
    let reader = Reader::new("model".into()).unwrap();
    reader.open("oversize".into(), String::new());
    assert_eq!(&*settled(&reader).translation, "訳(PDF page 0)");
    let renders = SMALL_PAGE_RENDERS.load(Ordering::SeqCst);
    reader.page(2);
    assert_eq!(&*settled(&reader).translation, "訳(PDF page 1)");
    reader.page(1);
    assert_eq!(&*settled(&reader).translation, "訳(PDF page 0)");
    assert_eq!(
        SMALL_PAGE_RENDERS.load(Ordering::SeqCst),
        renders,
        "resident page rendered again"
    );
}

#[test]
fn unsuccessful_search_preserves_a_completed_translation_and_image() {
    let reader = Reader::new("model".into()).unwrap();
    reader.open("search".into(), String::new());
    let before = settled(&reader);
    assert_eq!(before.phase, Phase::Ready);
    reader.find("absent query".into());
    let after = settled(&reader);
    assert_eq!(after.page, before.page);
    assert_eq!(after.source, before.source);
    assert_eq!(after.translation, before.translation);
    assert_eq!(
        after.image_id, before.image_id,
        "search miss would reset the viewport"
    );
}

#[test]
fn translation_settings_preserve_page_and_reuse_the_matching_style() {
    let reader = Reader::new("model".into()).unwrap();
    reader.open("search".into(), String::new());
    let standard = settled(&reader);
    reader.translation_options(true, true);
    let easy = settled(&reader);
    assert_eq!(&*easy.translation, "やさしい訳(PDF page 0)");
    assert_eq!(easy.image_id, standard.image_id);

    reader.translation_options(true, false);
    let cached = settled(&reader);
    assert!(std::sync::Arc::ptr_eq(
        &cached.translation,
        &standard.translation
    ));

    reader.select_model("bad-model".into());
    assert_eq!(settled(&reader).phase, Phase::Error);
    reader.select_model("model".into());
    let recovered = settled(&reader);
    assert!(std::sync::Arc::ptr_eq(
        &recovered.translation,
        &standard.translation
    ));

    reader.find("absent query".into());
    reader.cancel_find();
    assert!(settled(&reader).message.is_empty());
    reader.close();
    let view = reader.view(u64::MAX).unwrap();
    assert_eq!(view.phase, Phase::Idle);
    assert!(view.png.is_empty() && view.source.is_empty() && view.translation.is_empty());
}
