use crate::{
    document::{Document, OpenError, PageLayout, PdfComment, PdfRect, SOURCE_LIMIT},
    engine::Translator,
    ocr::{self, OcrError},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[repr(u32)]
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum Phase {
    #[default]
    Idle,
    Loading,
    ReadingImage,
    Translating,
    Ready,
    Empty,
    Error,
    Password,
    Paused,
    // Append to preserve the existing C ABI phase discriminants.
    Partial,
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct PagePosition {
    pub pdf_x: f64,
    pub pdf_y: f64,
    pub has_pdf_anchor: bool,
    pub text_offset: f64,
    pub has_text_anchor: bool,
}

#[derive(Default)]
struct DocumentMemory {
    last_page: u32,
    pages: HashMap<u32, PagePosition>,
}

#[derive(Default, Clone)]
pub struct View {
    pub revision: u64,
    /// Present for viewers that rasterize their own viewport from the shared, read-only PDF.
    pub document: Option<Arc<Document>>,
    pub image_id: u64,
    pub png: Arc<[u8]>,
    pub page_size: (f64, f64),
    pub page: u32,
    pub count: u32,
    pub phase: Phase,
    pub source: Arc<str>,
    pub translation: Arc<str>,
    pub comments: Arc<[CommentView]>,
    pub message: Arc<str>,
    pub ocr_language: Arc<str>,
    pub ocr_candidates: Arc<str>,
    pub ocr_enabled: bool,
    pub ocr_script_detected: bool,
    pub ocr_pending_language: bool,
    pub search_hit_id: u64,
    pub search_rects: Arc<[PdfRect]>,
    pub tile_id: u64,
    pub tile_png: Arc<[u8]>,
    pub tile_rect: PdfRect,
}

#[derive(Clone, Debug)]
pub struct CommentView {
    pub original: PdfComment,
    pub translation: Arc<str>,
    pub phase: Phase,
}

impl CommentView {
    pub fn translated_label(&self) -> &str {
        match self.phase {
            Phase::Ready | Phase::Partial | Phase::Error => &self.translation,
            Phase::Paused => "自動翻訳オフ",
            Phase::Translating => "翻訳中…",
            _ => "翻訳待ち",
        }
    }
}

#[derive(Default)]
enum Search {
    #[default]
    Idle,
    Pending(u64),
    Notice(Arc<str>),
}

#[derive(Clone)]
struct ActiveSearchHit {
    query: String,
    match_case: bool,
    page: u32,
    start: usize,
    end: usize,
}

#[derive(Clone, Default, PartialEq)]
struct OcrMode {
    enabled: bool,
    language: Arc<str>,
    rotation: u16,
}

#[derive(Clone, Copy)]
enum DiagnosticCode {
    SessionStarted,
    ModelReady,
    ModelFailed,
    PdfOpened,
    PdfFailed,
    PageTranslated,
    OcrFinished,
    SessionClosing,
}

impl DiagnosticCode {
    fn as_str(self) -> &'static str {
        match self {
            Self::SessionStarted => "session-started",
            Self::ModelReady => "model-ready",
            Self::ModelFailed => "model-failed",
            Self::PdfOpened => "pdf-opened",
            Self::PdfFailed => "pdf-failed",
            Self::PageTranslated => "page-translated",
            Self::OcrFinished => "ocr-finished",
            Self::SessionClosing => "session-closing",
        }
    }
}

struct Diagnostics {
    backend: &'static str,
    context: u32,
    threads: u32,
    model_load_seconds: f64,
    last_translation_seconds: f64,
    model_error: String,
    records: VecDeque<String>,
}

impl Default for Diagnostics {
    fn default() -> Self {
        Self {
            backend: "unloaded",
            context: 0,
            threads: 0,
            model_load_seconds: 0.0,
            last_translation_seconds: 0.0,
            model_error: String::new(),
            records: VecDeque::new(),
        }
    }
}

impl Diagnostics {
    fn record(&mut self, code: DiagnosticCode, page: u32, outcome: u32, seconds: f64) {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let elapsed = if seconds.is_finite() && (0.0..1e9).contains(&seconds) {
            seconds
        } else {
            0.0
        };
        let line = format!(
            "{secs} {} backend={} context={} threads={} page={} outcome={} seconds={elapsed:.3}\n",
            code.as_str(),
            self.backend,
            self.context,
            self.threads,
            page,
            outcome
        );
        if self.records.len() >= 64 {
            self.records.pop_front();
        }
        self.records.push_back(line);
    }
}

struct State {
    viewport_events: Option<async_channel::Sender<()>>,
    view: View,
    search: Search,
    search_hit: Option<ActiveSearchHit>,
    current_layout: Arc<PageLayout>,
    ocr: OcrMode,
    automatic: bool,
    easy: bool,
    model: Option<PathBuf>,
    current_path: Option<PathBuf>,
    reading_positions: HashMap<PathBuf, DocumentMemory>,
    reading_order: VecDeque<PathBuf>,
    diagnostics: Diagnostics,
}

impl Default for State {
    fn default() -> Self {
        let mut diagnostics = Diagnostics::default();
        diagnostics.record(DiagnosticCode::SessionStarted, 0, 0, 0.0);
        Self {
            viewport_events: None,
            view: View::default(),
            search: Search::Idle,
            search_hit: None,
            current_layout: Arc::new(PageLayout::default()),
            ocr: OcrMode::default(),
            automatic: true,
            easy: false,
            model: None,
            current_path: None,
            reading_positions: HashMap::new(),
            reading_order: VecDeque::new(),
            diagnostics,
        }
    }
}

impl State {
    fn changed(&mut self) {
        self.view.revision += 1;
        if let Some(tx) = &self.viewport_events {
            let _ = tx.try_send(());
        }
    }

    fn remember_document_page(&mut self, page: u32) {
        let Some(path) = self.current_path.clone() else {
            return;
        };
        if page == 0 {
            return;
        }
        if !self.reading_positions.contains_key(&path) {
            if self.reading_order.len() >= 64
                && let Some(oldest) = self.reading_order.pop_front()
            {
                self.reading_positions.remove(&oldest);
            }
            self.reading_order.push_back(path.clone());
        }
        self.reading_positions.entry(path).or_default().last_page = page;
    }

    fn translation_task(&mut self, id: u64) -> Option<ToTranslate> {
        self.view.translation = Arc::default();
        if self.view.ocr_pending_language {
            self.view.phase = Phase::Paused;
            return None;
        }
        self.view.phase = if self.view.source.is_empty() {
            Phase::Empty
        } else if self.automatic {
            Phase::Translating
        } else {
            Phase::Paused
        };
        (self.view.phase == Phase::Translating).then(|| ToTranslate {
            id,
            page: self.view.page,
            comment: None,
            source: self.view.source.clone(),
            easy: self.easy,
            model: self.model.clone(),
        })
    }

    fn comment_tasks(&mut self, id: u64, keep_ready: bool) -> Vec<ToTranslate> {
        let mut tasks = Vec::new();
        for (index, comment) in Arc::make_mut(&mut self.view.comments)
            .iter_mut()
            .enumerate()
        {
            if keep_ready && comment.phase == Phase::Ready {
                continue;
            }
            comment.translation = Arc::default();
            comment.phase = if self.automatic {
                Phase::Loading
            } else {
                Phase::Paused
            };
            if self.automatic {
                tasks.push(ToTranslate {
                    id,
                    page: self.view.page,
                    comment: Some(index),
                    source: comment.original.source.clone(),
                    easy: self.easy,
                    model: self.model.clone(),
                });
            }
        }
        tasks
    }
}

fn with_notice(notice: &str, message: &str) -> Arc<str> {
    if message.is_empty() {
        notice.into()
    } else if message.contains(notice) {
        message.into()
    } else {
        format!("{notice} {message}").into()
    }
}

fn finish_reason_label(reason: &str) -> &str {
    if reason.contains("生成上限") {
        "生成上限"
    } else if reason.contains("入力上限") {
        "ページ全文がモデルの入力容量を超えています"
    } else if reason.contains("復号") || reason.contains("UTF-8") {
        "不正なUTF-8出力"
    } else if reason.contains("空") || reason.contains("生成できませんでした") {
        "空の出力"
    } else if reason.contains("モデル") || reason.contains("フォルダー") {
        "モデルを利用できません"
    } else if reason == "cancelled" {
        "停止"
    } else if reason.is_empty() {
        "推論処理の失敗"
    } else {
        reason
    }
}

fn format_incomplete(partial: &str, reason: &str) -> String {
    if partial.trim().is_empty() {
        return String::new();
    }
    let label = finish_reason_label(reason);
    format!("{partial}\n［{label}：このページの翻訳は未完了です］\n")
}

#[derive(Default)]
struct Shared {
    generation: AtomicU64,
    tile_generation: AtomicU64,
    use_ocr_worker: AtomicBool,
    state: Mutex<State>,
}

impl Shared {
    fn active(&self, id: u64) -> bool {
        self.generation.load(Ordering::Acquire) == id
    }
    fn update(&self, id: u64, change: impl FnOnce(&mut View)) {
        let mut state = self.state.lock().unwrap();
        if self.active(id) {
            change(&mut state.view);
            state.changed();
        }
    }
    fn record_diag(&self, code: DiagnosticCode, page: u32, outcome: u32, seconds: f64) {
        let mut state = self.state.lock().unwrap();
        state.diagnostics.record(code, page, outcome, seconds);
    }
    fn load_page(&self, state: &mut State, id: u64, page: u32, count: u32) {
        self.generation.store(id, Ordering::Release);
        self.tile_generation.fetch_add(1, Ordering::AcqRel);
        state.search = Search::Idle;
        state.current_layout = Arc::new(PageLayout::default());
        state.remember_document_page(page);
        let ocr_enabled = state.ocr.enabled;
        let document = if page > 0 {
            state.view.document.take()
        } else {
            None
        };
        let page_size = document
            .as_ref()
            .and_then(|doc| doc.page_size((page - 1) as usize).ok())
            .unwrap_or_default();
        state.view = View {
            document,
            page_size,
            revision: state.view.revision,
            page,
            count,
            phase: Phase::Loading,
            ocr_enabled,
            ..View::default()
        };
        state.changed();
    }
    fn reload_source(&self, state: &mut State, id: u64) {
        let (page, count) = (state.view.page, state.view.count);
        let (png, image_id, size) = (
            state.view.png.clone(),
            state.view.image_id,
            state.view.page_size,
        );
        let (tile_id, tile_png, tile_rect) = (
            state.view.tile_id,
            state.view.tile_png.clone(),
            state.view.tile_rect,
        );
        let (search_hit_id, search_rects) =
            (state.view.search_hit_id, state.view.search_rects.clone());
        let layout = state.current_layout.clone();
        self.load_page(state, id, page, count);
        state.current_layout = layout;
        state.view.png = png;
        state.view.image_id = image_id;
        state.view.page_size = size;
        state.view.tile_id = tile_id;
        state.view.tile_png = tile_png;
        state.view.tile_rect = tile_rect;
        state.view.search_hit_id = search_hit_id;
        state.view.search_rects = search_rects;
    }
    fn search_context(&self, id: u64) -> Option<(u32, Option<ActiveSearchHit>)> {
        let state = self.state.lock().unwrap();
        matches!(state.search, Search::Pending(current) if current == id)
            .then(|| (state.view.page, state.search_hit.clone()))
    }
    fn finish_search(
        &self,
        id: u64,
        query: String,
        match_case: bool,
        found: Option<(u32, usize, usize, Vec<PdfRect>)>,
    ) -> Option<u32> {
        let mut state = self.state.lock().unwrap();
        if !matches!(state.search, Search::Pending(current) if current == id) {
            return None;
        }
        match found {
            Some((page, start, end, rects)) => {
                state.search_hit = Some(ActiveSearchHit {
                    query,
                    match_case,
                    page,
                    start,
                    end,
                });
                let next_hit_id = state.view.search_hit_id + 1;
                if page != state.view.page {
                    let count = state.view.count;
                    self.load_page(&mut state, id, page, count);
                    state.view.search_hit_id = next_hit_id;
                    state.view.search_rects = rects.into();
                    return Some(page);
                }
                state.search = Search::Idle;
                state.view.search_hit_id = next_hit_id;
                state.view.search_rects = rects.into();
                state.changed();
                None
            }
            None => {
                state.search_hit = None;
                state.view.search_rects = Arc::from([]);
                state.search = Search::Notice("一致する本文がありません。".into());
                state.changed();
                None
            }
        }
    }
    fn fail(&self, id: u64, reason: String) {
        self.fail_with_partial(id, String::new(), reason);
    }
    fn fail_with_partial(&self, id: u64, partial: String, reason: String) {
        let mut state = self.state.lock().unwrap();
        if self.active(id) {
            if state.view.phase == Phase::Translating {
                let kept = if !partial.trim().is_empty() {
                    format_incomplete(&partial, &reason)
                } else if !state.view.translation.trim().is_empty() {
                    format_incomplete(&state.view.translation, &reason)
                } else {
                    String::new()
                };
                state.view.translation = kept.into();
            }
            state.view.phase = Phase::Error;
            state.view.message = with_notice(&reason, &state.view.message);
        } else if matches!(state.search, Search::Pending(current) if current == id) {
            state.search = Search::Notice(reason.into());
        } else {
            return;
        }
        state.changed();
    }
}

struct TileRequest {
    token: u64,
    page: u32,
    scale: f64,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

enum Action {
    Open(PathBuf, String),
    Close,
    Page(u32),
    ImageReading(bool),
    OcrLanguage(Arc<str>),
    Rotation(u16),
    RenderTile(TileRequest),
    Find {
        query: String,
        backwards: bool,
        match_case: bool,
    },
    Translate(Vec<ToTranslate>),
}

struct Request {
    id: u64,
    action: Action,
}

struct ToTranslate {
    id: u64,
    page: u32,
    comment: Option<usize>,
    source: Arc<str>,
    easy: bool,
    model: Option<PathBuf>,
}

pub struct Reader {
    shared: Arc<Shared>,
    tx: Option<Sender<Request>>,
    workers: Vec<JoinHandle<()>>,
}

impl Reader {
    pub fn new(model: PathBuf) -> std::io::Result<Self> {
        Self::start(model, None)
    }

    /// The viewport owns display resolution and rendering. Wake it whenever a new view is available.
    pub fn for_viewport(model: PathBuf) -> std::io::Result<(Self, async_channel::Receiver<()>)> {
        let (tx, rx) = async_channel::bounded(1);
        Ok((Self::start(model, Some(tx))?, rx))
    }

    fn start(model: PathBuf, events: Option<async_channel::Sender<()>>) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                viewport_events: events,
                ..State::default()
            }),
            ..Shared::default()
        });
        let (tx, rx) = mpsc::channel();
        let (infer, inputs) = mpsc::channel();
        let s = shared.clone();
        let translation = thread::Builder::new()
            .name("translation".into())
            .spawn(move || translate_loop(s, inputs, model))?;
        let s = shared.clone();
        let pdf = thread::Builder::new()
            .name("pdf".into())
            .spawn(move || pdf_loop(s, rx, infer))?;
        Ok(Self {
            shared,
            tx: Some(tx),
            workers: vec![pdf, translation],
        })
    }

    pub fn set_use_ocr_worker(&self, enabled: bool) {
        self.shared.use_ocr_worker.store(enabled, Ordering::Release);
    }

    fn submit(&self, action: Action) {
        let mut state = self.shared.state.lock().unwrap();
        let id = state.view.revision + 1;
        let count = state.view.count;
        match &action {
            Action::Open(path, password) => {
                if password.is_empty() {
                    state.ocr = OcrMode::default();
                    state.search_hit = None;
                }
                state.current_path = Some(path.clone());
                self.shared.load_page(&mut state, id, 0, 0);
            }
            Action::ImageReading(enabled) if count > 0 && state.ocr.enabled != *enabled => {
                state.ocr.enabled = *enabled;
                self.shared.reload_source(&mut state, id);
            }
            Action::OcrLanguage(language)
                if count > 0 && state.ocr.enabled && state.ocr.language != *language =>
            {
                state.ocr.language = language.clone();
                self.shared.reload_source(&mut state, id);
            }
            Action::Rotation(degrees) => {
                if state.ocr.rotation == *degrees {
                    return;
                }
                state.ocr.rotation = *degrees;
                if count > 0 && state.ocr.enabled {
                    self.shared.reload_source(&mut state, id);
                } else {
                    return;
                }
            }
            Action::Close => {
                state.current_path = None;
                state.search_hit = None;
                state.ocr = OcrMode::default();
                self.shared.load_page(&mut state, id, 0, 0);
                state.view.phase = Phase::Idle;
            }
            Action::Page(page) if *page > 0 && *page <= count && *page != state.view.page => {
                self.shared.load_page(&mut state, id, *page, count);
            }
            Action::Find { .. } if state.view.page > 0 => {
                state.search = Search::Pending(id);
                state.changed();
            }
            Action::RenderTile(_) if state.view.page > 0 => {}
            _ => return,
        }
        drop(state);
        self.send(id, action);
    }

    fn send(&self, id: u64, action: Action) {
        if self
            .tx
            .as_ref()
            .unwrap()
            .send(Request { id, action })
            .is_err()
        {
            self.shared.fail(id, "読み込み処理が停止しました。".into());
        }
    }

    pub fn open(&self, path: PathBuf, password: String) {
        self.submit(Action::Open(path, password));
    }
    pub fn close(&self) {
        self.submit(Action::Close);
    }
    pub fn page(&self, page: u32) {
        self.submit(Action::Page(page));
    }
    pub fn image_reading(&self, enabled: bool) {
        self.submit(Action::ImageReading(enabled));
    }
    pub fn ocr_language(&self, language: &str) {
        self.submit(Action::OcrLanguage(language.into()));
    }
    pub fn rotation(&self, degrees: i32) {
        let normalized = (degrees.rem_euclid(360) / 90 * 90) as u16;
        self.submit(Action::Rotation(normalized));
    }
    pub fn request_tile(&self, scale: f64, x: f64, y: f64, width: f64, height: f64) {
        let page = self.shared.state.lock().unwrap().view.page;
        if page == 0 || !scale.is_finite() || scale <= 0.0 || width <= 0.0 || height <= 0.0 {
            return;
        }
        let token = self.shared.tile_generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.submit(Action::RenderTile(TileRequest {
            token,
            page,
            scale,
            x,
            y,
            width,
            height,
        }));
    }
    pub fn find(&self, query: String) {
        self.find_matching(query, false, false);
    }
    pub fn find_matching(&self, query: String, backwards: bool, match_case: bool) {
        if !query.trim().is_empty() {
            self.submit(Action::Find {
                query,
                backwards,
                match_case,
            });
        }
    }
    pub fn cancel_find(&self) {
        let mut state = self.shared.state.lock().unwrap();
        let changed = !matches!(state.search, Search::Idle)
            || state.search_hit.is_some()
            || !state.view.search_rects.is_empty();
        if changed {
            state.search = Search::Idle;
            state.search_hit = None;
            state.view.search_rects = Arc::from([]);
            state.changed();
        }
    }
    pub fn translation_options(&self, automatic: bool, easy: bool) {
        let mut state = self.shared.state.lock().unwrap();
        if state.automatic == automatic && state.easy == easy {
            return;
        }
        let same_style = state.easy == easy;
        state.automatic = automatic;
        state.easy = easy;
        if same_style
            && state.view.phase == Phase::Ready
            && state.view.comments.iter().all(|c| c.phase == Phase::Ready)
        {
            return;
        }
        self.refresh_translation(state, same_style);
    }
    pub fn select_model(&self, path: PathBuf) {
        let mut state = self.shared.state.lock().unwrap();
        if state.model.as_ref() == Some(&path)
            && state.view.phase != Phase::Error
            && !state.view.comments.iter().any(|c| c.phase == Phase::Error)
        {
            return;
        }
        state.model = Some(path);
        state.diagnostics.model_error.clear();
        self.refresh_translation(state, false);
    }
    fn refresh_translation(&self, mut state: std::sync::MutexGuard<'_, State>, keep_ready: bool) {
        if matches!(state.view.phase, Phase::Loading | Phase::ReadingImage) {
            return;
        }
        let translate_body = !state.view.ocr_pending_language
            && !state.view.source.is_empty()
            && !(keep_ready && state.view.phase == Phase::Ready);
        if !translate_body && state.view.comments.is_empty() {
            return;
        }
        let id = state.view.revision + 1;
        self.shared.generation.store(id, Ordering::Release);
        state.changed();
        if translate_body && state.view.phase == Phase::Error {
            state.view.message = Arc::default();
        }
        let mut tasks = Vec::new();
        if translate_body {
            tasks.extend(state.translation_task(id));
        }
        tasks.extend(state.comment_tasks(id, keep_ready));
        drop(state);
        if !tasks.is_empty() {
            self.send(id, Action::Translate(tasks));
        }
    }

    pub fn hit_test(&self, x: f64, y: f64, require_near: bool) -> Option<usize> {
        let layout = self.shared.state.lock().unwrap().current_layout.clone();
        layout.hit_test(x, y, require_near)
    }

    /// Reports whether the source byte offsets refer to the current PDF layout.
    pub fn source_has_selection_geometry(&self, source: &Arc<str>) -> bool {
        Arc::ptr_eq(
            &self.shared.state.lock().unwrap().current_layout.text,
            source,
        )
    }

    pub fn selection_rects(&self, start: usize, end: usize) -> Vec<PdfRect> {
        let layout = self.shared.state.lock().unwrap().current_layout.clone();
        layout.selection_rects(start, end)
    }

    pub fn selection_text(&self, start: usize, end: usize) -> String {
        let layout = self.shared.state.lock().unwrap().current_layout.clone();
        layout.selection_text(start, end)
    }

    pub fn save_position(&self, page: u32, pos: PagePosition) {
        if page == 0 {
            return;
        }
        let mut state = self.shared.state.lock().unwrap();
        let Some(path) = state.current_path.clone() else {
            return;
        };
        if !state.reading_positions.contains_key(&path) {
            if state.reading_order.len() >= 64
                && let Some(oldest) = state.reading_order.pop_front()
            {
                state.reading_positions.remove(&oldest);
            }
            state.reading_order.push_back(path.clone());
        }
        let entry = state.reading_positions.entry(path).or_default();
        entry.pages.insert(page, pos);
    }

    pub fn get_position(&self, page: u32) -> Option<PagePosition> {
        if page == 0 {
            return None;
        }
        let state = self.shared.state.lock().unwrap();
        let path = state.current_path.as_ref()?;
        state
            .reading_positions
            .get(path)
            .and_then(|doc| doc.pages.get(&page).copied())
    }

    pub fn diagnostics(&self, platform: &str) -> String {
        let state = self.shared.state.lock().unwrap();
        let d = &state.diagnostics;
        let engine = if cfg!(target_os = "macos") {
            "llama.cpp"
        } else {
            "Rust"
        };
        let mut out = format!(
            "Offline PDF Translator 0.4.2\n\
             Platform: {platform}\n\
             Engine: {engine} / PLaMo 3 Translate 0.8B\n\
             Supported metadata: plamo3 / tokenizer plamo3 / PFML3 profile\n\
             OCR: Tesseract 5.5.0 / Leptonica 1.85.0 / CLD2 (53 languages)\n\
             Backend: {}\n\
             Context: {}\n\
             Threads: {}\n\
             Model load seconds: {:.3}\n\
             Last translation seconds: {:.3}\n\
             Recent bounded diagnostic codes (no paths or document/model text):\n",
            d.backend, d.context, d.threads, d.model_load_seconds, d.last_translation_seconds
        );
        for line in &d.records {
            out.push_str(line);
        }
        out
    }

    pub fn view(&self, after: u64) -> Option<View> {
        let state = self.shared.state.lock().unwrap();
        (state.view.revision != after).then(|| {
            let mut view = state.view.clone();
            match &state.search {
                Search::Pending(_) => {
                    view.phase = Phase::Loading;
                    view.message = "検索中…".into();
                }
                Search::Notice(note) => view.message = with_notice(note, &view.message),
                Search::Idle => {}
            }
            view
        })
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        {
            let mut state = self.shared.state.lock().unwrap();
            let page = state.view.page;
            state
                .diagnostics
                .record(DiagnosticCode::SessionClosing, page, 0, 0.0);
            state.search = Search::Idle;
            self.shared.generation.store(0, Ordering::Release);
            self.shared.tile_generation.fetch_add(1, Ordering::AcqRel);
        }
        self.tx.take();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

struct CachedPage {
    ocr: OcrMode,
    ocr_language: Arc<str>,
    ocr_candidates: Arc<str>,
    ocr_script_detected: bool,
    ocr_pending_language: bool,
    page: u32,
    png: Arc<[u8]>,
    size: (f64, f64),
    layout: Arc<PageLayout>,
    source: Arc<str>,
    notice: Arc<str>,
}

impl CachedPage {
    fn bytes(&self) -> usize {
        self.png.len()
            + self.source.len()
            + self.notice.len()
            + self.layout.text.len()
            + self.layout.pieces.len() * std::mem::size_of::<crate::document::TextPiece>()
            + self.ocr.language.len()
            + self.ocr_language.len()
            + self.ocr_candidates.len()
    }
}

fn readable(text: &str) -> bool {
    text.chars().any(|c| !c.is_whitespace() && c != '\u{fffd}')
}

fn read_page(
    shared: &Shared,
    id: u64,
    doc: &Document,
    page: u32,
    ocr: OcrMode,
) -> Result<CachedPage, String> {
    let index = (page - 1) as usize;
    let size = doc.page_size(index)?;
    let viewport = shared.state.lock().unwrap().viewport_events.is_some();
    let mut image = None;
    let mut png = Arc::default();
    if !viewport {
        let full_page = doc.image(index)?;
        png = full_page.png()?;
        shared.update(id, |v| {
            if v.png.is_empty() {
                v.png = png.clone();
                v.image_id = id;
                v.page_size = size;
            }
        });
        image = Some(full_page);
    }
    if !shared.active(id) {
        return Err("cancelled".into());
    }
    let layout = Arc::new(doc.layout(index)?);
    let mut source: Arc<str> = layout.text.clone();
    let mut notice = Arc::default();
    let mut ocr_language: Arc<str> = Arc::default();
    let mut ocr_candidates: Arc<str> = Arc::default();
    let mut ocr_script_detected = false;
    let mut ocr_pending_language = false;

    if ocr.enabled || source.trim().is_empty() || source.contains('\u{fffd}') {
        if !shared.active(id) {
            return Err("cancelled".into());
        }
        if !readable(&source) {
            source = Arc::default();
        }
        shared.update(id, |v| {
            v.phase = Phase::ReadingImage;
            if source.len() <= SOURCE_LIMIT {
                v.source = source.clone();
            }
        });
        let ocr_start = Instant::now();
        let use_worker = shared.use_ocr_worker.load(Ordering::Acquire);
        let image = match image {
            Some(image) => image,
            None => {
                profiling::scope!("OCR rasterize full PDF page");
                doc.image(index)?
            }
        };
        match ocr::recognize(&image, &ocr.language, ocr.rotation, use_worker, || {
            !shared.active(id)
        }) {
            Ok(outcome) => {
                shared.record_diag(
                    DiagnosticCode::OcrFinished,
                    page,
                    u32::from(outcome.language != "und"),
                    ocr_start.elapsed().as_secs_f64(),
                );
                ocr_candidates = outcome.candidates.into();
                ocr_script_detected = outcome.script_detected;
                if ocr.enabled && ocr.language.is_empty() && outcome.language == "und" {
                    ocr_language = "und".into();
                    ocr_pending_language = true;
                    source = Arc::default();
                    notice =
                        "言語の自動判定に失敗。言語を選択すれば翻訳できる可能性があります。".into();
                } else if readable(&outcome.text) {
                    source = outcome.text.into();
                    ocr_language = outcome.language.into();
                    notice = "OCRで本文を読み取りました。".into();
                } else if ocr.enabled {
                    ocr_language = outcome.language.into();
                    source = Arc::default();
                    notice = "ページ画像から文字を見つけられませんでした。".into();
                }
            }
            Err(OcrError::Cancelled) => return Err("cancelled".into()),
            Err(OcrError::Message(e)) if source.is_empty() => {
                shared.record_diag(
                    DiagnosticCode::OcrFinished,
                    page,
                    2,
                    ocr_start.elapsed().as_secs_f64(),
                );
                return Err(e);
            }
            Err(OcrError::Message(e)) => {
                shared.record_diag(
                    DiagnosticCode::OcrFinished,
                    page,
                    2,
                    ocr_start.elapsed().as_secs_f64(),
                );
                notice = format!("{e} PDFの埋め込み本文を使用します。").into();
            }
        }
    }
    if source.len() > SOURCE_LIMIT {
        return Err("本文が長すぎるため、このページの翻訳を省略しました。".into());
    }
    Ok(CachedPage {
        ocr,
        ocr_language,
        ocr_candidates,
        ocr_script_detected,
        ocr_pending_language,
        page,
        png,
        size,
        layout,
        source,
        notice,
    })
}

fn next_search_cursor(text: &str, start: usize, end: usize) -> usize {
    if end > start {
        end.min(text.len())
    } else if start < text.len() {
        let mut next = start + 1;
        while next < text.len() && !text.is_char_boundary(next) {
            next += 1;
        }
        next
    } else {
        text.len()
    }
}

fn pdf_loop(shared: Arc<Shared>, rx: Receiver<Request>, tasks: Sender<ToTranslate>) {
    profiling::register_thread!("pdf");
    let mut document = None;
    let mut recent: VecDeque<CachedPage> = VecDeque::new();
    for Request { id, action } in rx {
        if !matches!(action, Action::Find { .. } | Action::RenderTile(_)) && !shared.active(id) {
            continue;
        }
        let mut has_page_comments = false;
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), String> {
                let page = match action {
                    Action::Open(path, password) => {
                        document = None;
                        recent.clear();
                        let started = Instant::now();
                        match Document::open(&path, &password) {
                            Ok(doc) => {
                                let count = u32::try_from(doc.count())
                                    .map_err(|_| "ページ数が上限を超えています。")?;
                                let doc = Arc::new(doc);
                                document = Some(doc.clone());
                                let initial_page = {
                                    let mut state = shared.state.lock().unwrap();
                                    let saved = state
                                        .reading_positions
                                        .get(&path)
                                        .map(|m| m.last_page)
                                        .filter(|&p| p >= 1 && p <= count)
                                        .unwrap_or(1);
                                    if shared.active(id) {
                                        state.remember_document_page(saved);
                                        if state.viewport_events.is_some() {
                                            state.view.page_size = doc
                                                .page_size((saved - 1) as usize)
                                                .unwrap_or_default();
                                            state.view.document = Some(doc);
                                        }
                                        state.view.page = saved;
                                        state.view.count = count;
                                        state.changed();
                                    }
                                    state.diagnostics.record(
                                        DiagnosticCode::PdfOpened,
                                        saved,
                                        0,
                                        started.elapsed().as_secs_f64(),
                                    );
                                    saved
                                };
                                initial_page
                            }
                            Err(OpenError::Password) => {
                                shared.update(id, |v| v.phase = Phase::Password);
                                return Ok(());
                            }
                            Err(OpenError::Message(e)) => {
                                shared.record_diag(
                                    DiagnosticCode::PdfFailed,
                                    0,
                                    1,
                                    started.elapsed().as_secs_f64(),
                                );
                                return Err(e);
                            }
                        }
                    }
                    Action::Close => {
                        document = None;
                        recent.clear();
                        return Ok(());
                    }
                    Action::Translate(jobs) => {
                        for job in jobs {
                            tasks.send(job).map_err(|_| "翻訳処理が停止しました。")?;
                        }
                        return Ok(());
                    }
                    Action::Page(page) => page,
                    Action::ImageReading(_) | Action::OcrLanguage(_) | Action::Rotation(_) => {
                        shared.state.lock().unwrap().view.page
                    }
                    Action::RenderTile(req) => {
                        if shared.tile_generation.load(Ordering::Acquire) != req.token {
                            return Ok(());
                        }
                        let Some(doc) = document.as_ref() else {
                            return Ok(());
                        };
                        let current_page = shared.state.lock().unwrap().view.page;
                        if current_page != req.page || req.page == 0 {
                            return Ok(());
                        }
                        if let Ok(tile) = doc.render_tile(
                            (req.page - 1) as usize,
                            req.scale,
                            req.x,
                            req.y,
                            req.width,
                            req.height,
                        ) && shared.tile_generation.load(Ordering::Acquire) == req.token
                        {
                            let mut state = shared.state.lock().unwrap();
                            if state.view.page == req.page {
                                state.view.tile_id = req.token;
                                state.view.tile_png = tile.png;
                                state.view.tile_rect = PdfRect {
                                    x: tile.x,
                                    y: tile.y,
                                    width: tile.width,
                                    height: tile.height,
                                };
                                state.changed();
                            }
                        }
                        return Ok(());
                    }
                    Action::Find {
                        query,
                        backwards,
                        match_case,
                    } => {
                        let Some((start_page, last_hit)) = shared.search_context(id) else {
                            return Ok(());
                        };
                        let doc = document.as_ref().ok_or("PDFが開かれていません。")?;
                        let total = doc.count();
                        let start_idx = (start_page as usize).saturating_sub(1);
                        let continuing = last_hit.as_ref().filter(|h| {
                            h.page == start_page
                                && h.match_case == match_case
                                && if match_case {
                                    h.query == query
                                } else {
                                    h.query.to_lowercase() == query.to_lowercase()
                                }
                        });

                        let mut found: Option<(u32, usize, usize, Vec<PdfRect>)> = None;

                        if let Ok(layout) = doc.layout(start_idx) {
                            let cursor = match continuing {
                                Some(hit) if backwards => hit.start,
                                Some(hit) => next_search_cursor(&layout.text, hit.start, hit.end),
                                None if backwards => layout.text.len(),
                                None => 0,
                            };
                            if let Some((s, e)) =
                                layout.find_in_page(&query, cursor, backwards, match_case)
                            {
                                let rects = layout.selection_rects(s, e);
                                found = Some((start_page, s, e, rects));
                            }
                        }

                        if found.is_none() {
                            for offset in 1..total {
                                if shared.search_context(id).is_none() {
                                    return Ok(());
                                }
                                let index = if backwards {
                                    (total + start_idx - offset) % total
                                } else {
                                    (start_idx + offset) % total
                                };
                                if let Ok(layout) = doc.layout(index) {
                                    let cursor = if backwards { layout.text.len() } else { 0 };
                                    if let Some((s, e)) =
                                        layout.find_in_page(&query, cursor, backwards, match_case)
                                    {
                                        let rects = layout.selection_rects(s, e);
                                        found = Some((index as u32 + 1, s, e, rects));
                                        break;
                                    }
                                }
                            }
                        }

                        if found.is_none()
                            && continuing.is_some()
                            && let Ok(layout) = doc.layout(start_idx)
                        {
                            let cursor = if backwards { layout.text.len() } else { 0 };
                            if let Some((s, e)) =
                                layout.find_in_page(&query, cursor, backwards, match_case)
                            {
                                let rects = layout.selection_rects(s, e);
                                found = Some((start_page, s, e, rects));
                            }
                        }

                        let Some(page) = shared.finish_search(id, query, match_case, found) else {
                            return Ok(());
                        };
                        page
                    }
                };
                let doc = document.as_ref().ok_or("PDFが開かれていません。")?;
                if !shared.active(id) {
                    return Ok(());
                }
                let comments = doc.comments((page - 1) as usize)?;
                has_page_comments = !comments.is_empty();
                if has_page_comments {
                    shared.update(id, |v| {
                        v.comments = comments
                            .into_iter()
                            .map(|original| CommentView {
                                original,
                                translation: Arc::default(),
                                phase: Phase::Loading,
                            })
                            .collect()
                    });
                }
                let mut ocr = shared.state.lock().unwrap().ocr.clone();
                if !ocr.enabled {
                    ocr.language = Arc::default();
                    ocr.rotation = 0;
                }
                let cached = match recent
                    .iter()
                    .position(|entry| entry.page == page && entry.ocr == ocr)
                    .and_then(|i| recent.remove(i))
                {
                    Some(hit) => hit,
                    None => read_page(&shared, id, doc, page, ocr)?,
                };
                let task = {
                    let mut state = shared.state.lock().unwrap();
                    if !shared.active(id) {
                        return Ok(());
                    }
                    if state.viewport_events.is_none() && state.view.png.is_empty() {
                        state.view.png = cached.png.clone();
                        state.view.image_id = id;
                        state.view.page_size = cached.size;
                    }
                    state.current_layout = cached.layout.clone();
                    state.view.ocr_enabled = state.ocr.enabled;
                    state.view.ocr_language = cached.ocr_language.clone();
                    state.view.ocr_candidates = cached.ocr_candidates.clone();
                    state.view.ocr_script_detected = cached.ocr_script_detected;
                    state.view.ocr_pending_language = cached.ocr_pending_language;
                    state.view.source = cached.source.clone();
                    state.view.message = cached.notice.clone();
                    state.changed();
                    state.translation_task(id)
                };
                const PAGE_CACHE_LIMIT: usize = 24 * 1024 * 1024;
                if cached.bytes() <= PAGE_CACHE_LIMIT {
                    recent.push_front(cached);
                    while recent.len() > 8
                        || recent.iter().map(CachedPage::bytes).sum::<usize>() > PAGE_CACHE_LIMIT
                    {
                        recent.pop_back();
                    }
                }
                if let Some(task) = task {
                    tasks.send(task).map_err(|_| "翻訳処理が停止しました。")?;
                }
                Ok(())
            }));
        match result {
            Ok(Err(e)) => shared.fail(id, e),
            Err(_) => shared.fail(id, "このページを処理できません。".into()),
            _ => {}
        }
        if has_page_comments {
            let mut state = shared.state.lock().unwrap();
            if shared.active(id) {
                for task in state.comment_tasks(id, false) {
                    let index = task.comment.unwrap();
                    if tasks.send(task).is_err() {
                        let row = &mut Arc::make_mut(&mut state.view.comments)[index];
                        row.phase = Phase::Error;
                        row.translation = "翻訳処理が停止しました。".into();
                    }
                }
                state.changed();
            }
        }
    }
}

struct Cache {
    values: HashMap<[u8; 32], Arc<str>>,
    order: VecDeque<[u8; 32]>,
    bytes: usize,
}
impl Cache {
    fn new() -> Self {
        Self {
            values: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
        }
    }
    fn get(&mut self, key: &[u8; 32]) -> Option<Arc<str>> {
        let value = self.values.get(key)?.clone();
        self.order.retain(|k| k != key);
        self.order.push_back(*key);
        Some(value)
    }
    fn insert(&mut self, key: [u8; 32], value: Arc<str>) {
        const LIMIT: usize = 256 * 1024 * 1024;
        let size = value.len() + 128;
        if size > LIMIT {
            return;
        }
        while self.bytes + size > LIMIT || self.values.len() >= 4096 {
            let oldest = self.order.pop_front().unwrap();
            self.bytes -= self.values.remove(&oldest).unwrap().len() + 128;
        }
        self.bytes += size;
        self.order.push_back(key);
        self.values.insert(key, value);
    }
}

fn repeating_suffix(text: &str) -> bool {
    let bytes = text.as_bytes();
    (1..=240.min(bytes.len() / 6)).any(|period| {
        let copies = 6.max(72_usize.div_ceil(period));
        let Some(start) = bytes.len().checked_sub(period * copies) else {
            return false;
        };
        let unit = &bytes[bytes.len() - period..];
        bytes[start..]
            .rchunks_exact(period)
            .skip(1)
            .all(|part| part == unit)
            && std::str::from_utf8(unit).is_ok_and(|s| s.chars().any(char::is_alphanumeric))
    })
}

fn recovery_split(source: &str) -> Option<usize> {
    let midpoint = source.len() / 2;
    let content = source.trim();
    let leading = source.len() - source.trim_start().len();
    let end_of_content = leading + content.len();
    let boundaries = source
        .char_indices()
        .map(|(i, ch)| (i + ch.len_utf8(), ch))
        .filter(|&(end, _)| leading < end && end < end_of_content);
    let sentence = boundaries
        .clone()
        .filter(|&(end, ch)| {
            matches!(ch, '\n' | '。' | '！' | '？')
                || (matches!(ch, '.' | '!' | '?') && source[end..].starts_with(char::is_whitespace))
        })
        .map(|(end, _)| end)
        .min_by_key(|i| i.abs_diff(midpoint));
    if sentence.is_some() || content.chars().count() <= 160 {
        return sentence;
    }
    boundaries
        .min_by_key(|&(end, ch)| {
            let distance = end.abs_diff(midpoint);
            (distance > content.len() / 4, !ch.is_whitespace(), distance)
        })
        .map(|(end, _)| end)
}

#[derive(Debug, PartialEq)]
struct TranslateFailure {
    partial: String,
    reason: String,
}

const OMITTED_TRANSLATION: &str = "〔反復のため、この箇所の訳を省略〕";

/// Byte ranges refer to our own generated omission markers, not text matched in
/// the model's output. Keeping the source permits a retry without retranslating
/// the correctly translated prefix or suffix.
#[derive(Debug, PartialEq)]
struct Omission {
    start: usize,
    end: usize,
    source: String,
}

#[derive(Debug, PartialEq)]
struct RecoveredTranslation {
    text: String,
    omissions: Vec<Omission>,
}

impl RecoveredTranslation {
    fn phase(&self) -> Phase {
        if self.omissions.is_empty() {
            Phase::Ready
        } else {
            Phase::Partial
        }
    }

    fn bytes(&self) -> usize {
        self.text.capacity()
            + self.omissions.capacity() * std::mem::size_of::<Omission>()
            + self
                .omissions
                .iter()
                .map(|o| o.source.capacity())
                .sum::<usize>()
            + 128
    }
}

/// Separate, small, session-local retry memo. Partial results never enter the
/// success cache. A later generation may retry each entry once; repeated jobs
/// in the same generation, or a second revisit, display the partial result.
struct PartialEntry {
    key: [u8; 32],
    generation: u64,
    retry_available: bool,
    result: Arc<RecoveredTranslation>,
}

#[derive(Default)]
struct PartialCache {
    entries: VecDeque<PartialEntry>,
}

impl PartialCache {
    fn take_for_visit(
        &mut self,
        key: &[u8; 32],
        generation: u64,
    ) -> Option<(Arc<RecoveredTranslation>, bool)> {
        let i = self.entries.iter().position(|e| &e.key == key)?;
        let mut entry = self.entries.remove(i)?;
        let retry = entry.retry_available && entry.generation != generation;
        if retry {
            // Consume the budget before inference, including cancellation.
            entry.retry_available = false;
        }
        let result = entry.result.clone();
        self.entries.push_back(entry);
        Some((result, retry))
    }

    fn remove(&mut self, key: &[u8; 32]) {
        self.entries.retain(|e| &e.key != key);
    }

    fn insert(
        &mut self,
        key: [u8; 32],
        generation: u64,
        result: Arc<RecoveredTranslation>,
        retry_available: bool,
    ) {
        const BYTE_LIMIT: usize = 8 * 1024 * 1024;
        const ENTRY_LIMIT: usize = 64;
        self.remove(&key);
        let bytes = result.bytes();
        if bytes > BYTE_LIMIT {
            return;
        }
        self.entries.push_back(PartialEntry {
            key,
            generation,
            result,
            retry_available,
        });
        while self.entries.len() > ENTRY_LIMIT
            || self.entries.iter().map(|e| e.result.bytes()).sum::<usize>() > BYTE_LIMIT
        {
            self.entries.pop_front();
        }
    }
}

fn cancelled_failure() -> TranslateFailure {
    TranslateFailure {
        partial: String::new(),
        reason: "cancelled".into(),
    }
}

/// Replace only recorded omissions, preserving all successful text verbatim.
/// A failed or still-looping retry leaves a marker; cancellation publishes no
/// replacement. Retry budget is tracked by the caller, not by the model.
fn retry_omissions(
    prior: &RecoveredTranslation,
    cancelled: impl Fn() -> bool,
    mut generate: impl FnMut(&str, &dyn Fn() -> bool, &mut dyn FnMut(&str)) -> Result<String, String>,
) -> Result<RecoveredTranslation, TranslateFailure> {
    let mut text = String::new();
    let mut omissions = Vec::new();
    let mut cursor = 0;
    for omission in &prior.omissions {
        if cancelled() {
            return Err(cancelled_failure());
        }
        text.push_str(&prior.text[cursor..omission.start]);
        let start = text.len();
        match translate_with_recovery(&omission.source, &cancelled, &mut generate, |_| {}) {
            Ok(recovered) if !recovered.text.trim().is_empty() => {
                text.push_str(&recovered.text);
                omissions.extend(recovered.omissions.into_iter().map(|o| Omission {
                    start: start + o.start,
                    end: start + o.end,
                    source: o.source,
                }));
            }
            Err(failure) if failure.reason == "cancelled" => return Err(failure),
            _ => {
                text.push_str(&prior.text[omission.start..omission.end]);
                omissions.push(Omission {
                    start,
                    end: text.len(),
                    source: omission.source.clone(),
                });
            }
        }
        cursor = omission.end;
    }
    text.push_str(&prior.text[cursor..]);
    if cancelled() {
        return Err(cancelled_failure());
    }
    Ok(RecoveredTranslation { text, omissions })
}

fn translate_with_recovery(
    source: &str,
    cancelled: impl Fn() -> bool,
    mut generate: impl FnMut(&str, &dyn Fn() -> bool, &mut dyn FnMut(&str)) -> Result<String, String>,
    mut preview: impl FnMut(&str),
) -> Result<RecoveredTranslation, TranslateFailure> {
    let mut pending = vec![source];
    let mut complete = String::new();
    let mut omissions = Vec::new();
    while let Some(part) = pending.pop() {
        if cancelled() {
            return Err(TranslateFailure {
                partial: String::new(),
                reason: "cancelled".into(),
            });
        }
        let base = complete.len();
        if base > 0 {
            complete.push('\n');
        }
        let start = complete.len();
        let looping = std::cell::Cell::new(false);
        let result = generate(part, &|| looping.get() || cancelled(), &mut |chunk| {
            if looping.get() {
                return;
            }
            let old = complete.len();
            complete.push_str(chunk);
            for (i, ch) in chunk.char_indices() {
                if repeating_suffix(&complete[start..old + i + ch.len_utf8()]) {
                    looping.set(true);
                    return;
                }
            }
            preview(&complete);
        });
        if cancelled() {
            return Err(TranslateFailure {
                partial: String::new(),
                reason: "cancelled".into(),
            });
        }
        if looping.get() {
            complete.truncate(start);
            if let Some(mid) = recovery_split(part) {
                complete.truncate(base);
                let (left, right) = part.split_at(mid);
                pending.extend([right.trim(), left.trim()]);
            } else {
                complete.push_str(OMITTED_TRANSLATION);
                omissions.push(Omission {
                    start,
                    end: complete.len(),
                    source: part.to_owned(),
                });
            }
            preview(&complete);
        } else {
            match result {
                Ok(text) => {
                    complete.truncate(start);
                    complete.push_str(&text);
                }
                Err(reason) => {
                    return Err(TranslateFailure {
                        partial: complete,
                        reason,
                    });
                }
            }
        }
    }
    Ok(RecoveredTranslation {
        text: complete,
        omissions,
    })
}

fn translate_loop(shared: Arc<Shared>, rx: Receiver<ToTranslate>, path: PathBuf) {
    profiling::register_thread!("translation");
    let mut model: Option<Translator> = None;
    let mut loaded_path: Option<PathBuf> = None;
    let mut load_failure: Option<(u64, String)> = None;
    let mut cache = Cache::new();
    let mut partial_cache = PartialCache::default();
    for ToTranslate {
        id,
        page,
        comment,
        source,
        easy,
        model: selected,
    } in rx
    {
        if !shared.active(id) {
            continue;
        }
        if let Some(index) = comment {
            shared.update(id, |v| {
                Arc::make_mut(&mut v.comments)[index].phase = Phase::Translating
            });
        }
        profiling::scope!("Reader::translate page");
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || -> Result<(Phase, Arc<str>), TranslateFailure> {
                let selected = selected.as_ref().unwrap_or(&path);
                if model.is_none() || loaded_path.as_ref() != Some(selected) {
                    if let Some((_, reason)) = load_failure
                        .as_ref()
                        .filter(|(generation, _)| *generation == id)
                    {
                        return Err(TranslateFailure {
                            partial: String::new(),
                            reason: reason.clone(),
                        });
                    }
                    let load_start = Instant::now();
                    match Translator::open(selected) {
                        Ok(opened) => {
                            let elapsed = load_start.elapsed().as_secs_f64();
                            let info = opened.info().clone();
                            {
                                let mut state = shared.state.lock().unwrap();
                                state.diagnostics.backend = info.backend;
                                state.diagnostics.context = info.context;
                                state.diagnostics.threads = info.threads;
                                state.diagnostics.model_load_seconds = elapsed;
                                state.diagnostics.model_error.clear();
                                state.diagnostics.record(
                                    DiagnosticCode::ModelReady,
                                    page,
                                    0,
                                    elapsed,
                                );
                            }
                            model = Some(opened);
                            loaded_path = Some(selected.clone());
                        }
                        Err(e) => {
                            load_failure = Some((id, e.clone()));
                            let elapsed = load_start.elapsed().as_secs_f64();
                            {
                                let mut state = shared.state.lock().unwrap();
                                state.diagnostics.model_error = e.clone();
                                state.diagnostics.record(
                                    DiagnosticCode::ModelFailed,
                                    page,
                                    1,
                                    elapsed,
                                );
                            }
                            return Err(TranslateFailure {
                                partial: String::new(),
                                reason: e,
                            });
                        }
                    }
                }
                let active_model = model.as_ref().unwrap();
                let mut hash = Sha256::new();
                hash.update(active_model.info().digest);
                hash.update([u8::from(easy)]);
                hash.update(source.as_bytes());
                let key = hash.finalize().into();
                if let Some(hit) = cache.get(&key) {
                    return Ok((Phase::Ready, hit));
                }
                if !shared.active(id) {
                    return Err(TranslateFailure {
                        partial: String::new(),
                        reason: "cancelled".into(),
                    });
                }
                let trans_start = Instant::now();
                let prior = partial_cache.take_for_visit(&key, id);
                let retrying = prior.is_some();
                let recovered = if let Some((prior, retry)) = prior {
                    if !retry {
                        return Ok((Phase::Partial, prior.text.as_str().into()));
                    }
                    // Leave the existing partial text visible during the retry.
                    if comment.is_none() {
                        shared.update(id, |v| v.translation = prior.text.as_str().into());
                    }
                    retry_omissions(
                        &prior,
                        || !shared.active(id),
                        |part, stop, emit| {
                            model.as_mut().unwrap().translate(part, easy, stop, emit)
                        },
                    )?
                } else {
                    let mut last_publish: Option<Instant> = None;
                    translate_with_recovery(
                        &source,
                        || !shared.active(id),
                        |part, stop, emit| {
                            model.as_mut().unwrap().translate(part, easy, stop, emit)
                        },
                        |partial| {
                            let now = Instant::now();
                            if last_publish.is_none_or(|last| {
                                now.duration_since(last) >= Duration::from_millis(75)
                            }) {
                                profiling::scope!("Reader::publish translation");
                                last_publish = Some(now);
                                if comment.is_none() {
                                    shared.update(id, |v| v.translation = partial.into());
                                }
                            }
                        },
                    )?
                };
                let elapsed = trans_start.elapsed().as_secs_f64();
                if recovered.text.trim().is_empty() {
                    shared.record_diag(DiagnosticCode::PageTranslated, page, 2, elapsed);
                    return Err(TranslateFailure {
                        partial: String::new(),
                        reason: "訳文を生成できませんでした。".into(),
                    });
                }
                let phase = recovered.phase();
                {
                    let mut state = shared.state.lock().unwrap();
                    state.diagnostics.last_translation_seconds = elapsed;
                    state.diagnostics.record(
                        DiagnosticCode::PageTranslated,
                        page,
                        if phase == Phase::Ready { 0 } else { 3 },
                        elapsed,
                    );
                }
                if phase == Phase::Ready {
                    partial_cache.remove(&key);
                    let value: Arc<str> = recovered.text.into();
                    cache.insert(key, value.clone());
                    Ok((phase, value))
                } else {
                    let value: Arc<str> = recovered.text.as_str().into();
                    partial_cache.insert(key, id, Arc::new(recovered), !retrying);
                    Ok((phase, value))
                }
            },
        ));
        let result = result.unwrap_or_else(|_| {
            model = None;
            loaded_path = None;
            Err(TranslateFailure {
                partial: String::new(),
                reason: "翻訳処理を続行できません。".into(),
            })
        });
        if let Some(index) = comment {
            shared.update(id, |v| {
                let row = &mut Arc::make_mut(&mut v.comments)[index];
                match result {
                    Ok((phase, text)) => {
                        row.phase = phase;
                        row.translation = text;
                    }
                    Err(failure) => {
                        row.phase = Phase::Error;
                        row.translation = format!(
                            "{}［コメントの翻訳未完了：{}］",
                            failure.partial,
                            finish_reason_label(&failure.reason)
                        )
                        .into();
                    }
                }
            });
            continue;
        }
        match result {
            Ok((phase, text)) => shared.update(id, |v| {
                v.translation = text;
                v.phase = phase;
            }),
            Err(failure) => {
                if failure.reason != "cancelled" {
                    shared.fail_with_partial(id, failure.partial, failure.reason);
                }
            }
        }
    }
}
