use std::{ops::Range, path::PathBuf, time::Duration};

use crate::accessibility::{AccessibleControl, Palette, tab, with_text};
use gpui::{prelude::*, *};
mod comments;
mod keyboard;
#[cfg(all(test, target_os = "macos"))]
mod macos_tests;
use comments::{CommentPanes, CommentSide};
use pdf_reader::{PagePosition, PdfRect, Phase, Reader, View};

use crate::{
    file_dialog::FileKind,
    input::TextInput,
    paper::{Paper, Zoom},
};

#[cfg(windows)]
use crate::file_picker::{FilePicker, PickerAssets, PickerEvent};

#[cfg(all(windows, feature = "bench-support"))]
pub mod benchmark;

const SHORTCUT: &str = if cfg!(windows) { "Ctrl+" } else { "⌘" };
const UI_FONT: &str = if cfg!(windows) {
    "Segoe UI"
} else {
    ".SystemUIFont"
};
const TITLE: &str = "Offline PDF Translator";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    File,
    Recent,
    Selection,
    View,
    Translation,
    Model,
    Help,
    Zoom,
    Ocr,
    Paper,
}

#[derive(Clone)]
enum Command {
    Open,
    ShowRecent,
    Recent(PathBuf),
    Close,
    Quit,
    Prev,
    Next,
    Copy,
    CopySource,
    SelectAll,
    Find,
    FindBack,
    FindNext,
    HideFind,
    MatchCase,
    ZoomIn,
    ZoomOut,
    Zoom(Zoom),
    Rotate(i32),
    EqualPanes,
    TextSize,
    PageNumber,
    Auto,
    Style(bool),
    PickModel,
    Ocr,
    OcrLanguage(String),
    Help,
    Diagnostics,
    Licenses,
    ModelLicense,
    About,
    AcceptDialog,
    DismissDialog,
}

enum Dialog {
    Info(&'static str, String),
    #[cfg(windows)]
    FilePicker(Entity<FilePicker>),
    Password,
    TextSize,
}

pub struct Viewer {
    colors: Palette,
    keyboard: keyboard::Keyboard,
    reader: Reader,
    view: View,
    path: Option<PathBuf>,
    recent: Vec<PathBuf>,
    paper: Paper,
    paper_focus: FocusHandle,
    paper_text_selection: Option<(usize, usize)>,
    body_focus: FocusHandle,
    body_scroll: ScrollHandle,
    body_layout: TextLayout,
    body_selection: Option<(usize, usize)>,
    body_dragging: bool,
    body_offset: Option<f64>,
    comments: CommentPanes,
    page: Entity<TextInput>,
    zoom: Entity<TextInput>,
    search: Entity<TextInput>,
    password: Entity<TextInput>,
    font_input: Entity<TextInput>,
    search_visible: bool,
    match_case: bool,
    automatic: bool,
    easy: bool,
    font_points: f32,
    split: f32,
    resizing: bool,
    space: bool,
    menu: Option<Menu>,
    paper_menu_position: Point<Pixels>,
    dialog: Option<Dialog>,
    file_dialog_open: bool,
    languages: Vec<(String, String)>,
    language_choice: String,
    cpu_last: Option<(u64, u64)>,
    cpu: Option<u64>,
}

impl Viewer {
    fn new(
        reader: Reader,
        changes: async_channel::Receiver<()>,
        start: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        profiling::scope!("Viewer::new");
        let mut viewer = Self {
            colors: Palette::current(),
            keyboard: keyboard::Keyboard::new(cx),
            reader,
            view: View::default(),
            path: None,
            recent: Vec::new(),
            paper: Paper::new(),
            paper_focus: cx.focus_handle().tab_stop(true),
            paper_text_selection: None,
            body_focus: cx.focus_handle().tab_stop(true),
            body_scroll: ScrollHandle::new(),
            body_layout: TextLayout::default(),
            body_selection: None,
            body_dragging: false,
            body_offset: None,
            comments: CommentPanes::new(cx),
            page: cx.new(|cx| TextInput::new("ページ番号", "", false, cx)),
            zoom: cx.new(|cx| TextInput::new("原文の倍率（%）", "", false, cx)),
            search: cx.new(|cx| TextInput::new("PDF内を検索", "PDF内を検索", false, cx)),
            password: cx.new(|cx| TextInput::new("PDFのパスワード", "パスワード", true, cx)),
            font_input: cx.new(|cx| TextInput::new("訳文の文字サイズ（pt）", "", false, cx)),
            search_visible: false,
            match_case: false,
            automatic: true,
            easy: false,
            font_points: 11.,
            split: 0.5,
            resizing: false,
            space: false,
            menu: None,
            paper_menu_position: point(px(0.), px(0.)),
            dialog: None,
            file_dialog_open: false,
            languages: pdf_reader::ocr_languages()
                .lines()
                .filter_map(|row| row.split_once('\t'))
                .map(|(tag, label)| (tag.to_owned(), label.to_owned()))
                .collect(),
            language_choice: String::new(),
            cpu_last: None,
            cpu: None,
        };
        viewer.keyboard.open.focus(window, cx);
        if let Some(path) = start.filter(|path| path.is_file()) {
            viewer.open(path, window, cx);
        }
        cx.spawn_in(window, async move |this, cx| {
            while changes.recv().await.is_ok() {
                if this
                    .update_in(cx, |viewer, window, cx| viewer.update_view(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let clock = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                clock.timer(Duration::from_secs(1)).await;
                if this
                    .update_in(cx, |viewer, _, cx| {
                        viewer.cpu = cpu_percent(&mut viewer.cpu_last);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        viewer
    }

    fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut App) {
        profiling::scope!("Viewer::open PDF");
        self.save_position();
        self.recent.retain(|seen| seen != &path);
        self.recent.insert(0, path.clone());
        self.recent.truncate(12);
        self.path = Some(path.clone());
        self.language_choice.clear();
        self.paper.angle = 0;
        self.paper_focus.focus(window, cx);
        self.reader.open(path, String::new());
    }

    fn save_position(&self) {
        if self.view.page == 0 {
            return;
        }
        let position = self.paper.bounds.get().zip(self.paper.projection());
        let (x, y) = position.map_or((0., 0.), |(bounds, projection)| {
            projection.to_pdf(bounds.center())
        });
        self.reader.save_position(
            self.view.page,
            PagePosition {
                pdf_x: x,
                pdf_y: y,
                has_pdf_anchor: position.is_some(),
                text_offset: f32::from(-self.body_scroll.offset().y).into(),
                has_text_anchor: true,
            },
        );
    }

    fn update_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        profiling::scope!("Viewer::apply reader update");
        if let Some(next) = self.reader.view(self.view.revision) {
            let new_document = match (&self.view.document, &next.document) {
                (Some(a), Some(b)) => !std::sync::Arc::ptr_eq(a, b),
                (None, None) => false,
                _ => true,
            };
            if new_document {
                self.paper.set_document(next.document.clone(), window, cx);
            }
            let new_page = new_document || next.page != self.view.page;
            if new_page || next.comments.is_empty() && !self.view.comments.is_empty() {
                if self.comments.focused(window) {
                    self.paper_focus.focus(window, cx);
                }
                self.keyboard.reading = None;
                self.comments.reset();
            }
            if new_page || !std::sync::Arc::ptr_eq(&self.view.source, &next.source) {
                self.paper_text_selection = None;
            }
            if new_page {
                self.paper.set_page(next.page, next.page_size);
                self.body_selection = None;
                let previous = self.reader.get_position(next.page);
                self.body_offset = Some(
                    previous
                        .filter(|p| p.has_text_anchor)
                        .map_or(0., |p| p.text_offset),
                );
                if let Some(p) = previous.filter(|p| p.has_pdf_anchor) {
                    self.paper.reveal(PdfRect {
                        x: p.pdf_x,
                        y: p.pdf_y,
                        ..Default::default()
                    });
                }
            }
            if new_page || next.search_hit_id != self.view.search_hit_id {
                self.paper.search = next.search_rects.clone();
                if let Some(mark) = self.paper.search.first().copied() {
                    self.paper.reveal(mark);
                }
                self.paper.request_frame(window);
            }
            if next.page != self.view.page {
                let page = if next.page == 0 {
                    String::new()
                } else {
                    next.page.to_string()
                };
                self.page.update(cx, |input, cx| input.set(page, cx));
            }
            if next.phase == Phase::Password && self.view.phase != Phase::Password {
                self.menu = None;
                self.keyboard.restore = Some(self.keyboard.open.clone());
                self.dialog = Some(Dialog::Password);
                self.password.update(cx, |input, cx| {
                    input.set("", cx);
                    input.focus_handle(cx).focus(window, cx);
                });
            }
            if next.phase == Phase::Idle || next.phase == Phase::Error || new_page {
                let title = self
                    .path
                    .as_ref()
                    .and_then(|path| path.file_name())
                    .map_or_else(
                        || TITLE.to_owned(),
                        |name| format!("{} — {TITLE}", name.to_string_lossy()),
                    );
                window.set_window_title(&title);
            }
            self.view = next;
            cx.notify();
        }
        if let Some(y) = self
            .body_offset
            .filter(|_| !self.view.translation.is_empty())
        {
            self.body_scroll.set_offset(point(px(0.), px(-(y as f32))));
            self.body_offset = None;
            cx.notify();
        }
    }

    fn navigate(&mut self, page: u32, window: &mut Window, cx: &mut Context<Self>) {
        if (1..=self.view.count).contains(&page) && page != self.view.page {
            self.save_position();
            self.reader.page(page);
            self.update_view(window, cx);
        }
    }

    fn pick_file(&mut self, kind: FileKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        #[cfg(windows)]
        if let FileKind::Model = kind {
            self.pick_model(window, cx);
            return;
        }
        #[cfg(windows)]
        let dialog = crate::open_pdf_dialog::open(window);
        #[cfg(target_os = "macos")]
        let dialog = crate::file_dialog::macos::open(window, kind);
        let receive = match dialog {
            Ok(receive) => receive,
            Err(error) => {
                self.open_info(window, cx, kind.title(), error);
                return;
            }
        };
        self.file_dialog_open = true;
        cx.spawn_in(window, async move |this, cx| {
            let selected = receive
                .recv()
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.file_dialog_open = false;
                match selected {
                    Ok(Some(path)) if kind.accepts(&path) => match kind {
                        FileKind::Pdf => {
                            if matches!(viewer.dialog.take(), Some(Dialog::Password)) {
                                viewer.password.update(cx, |input, cx| input.set("", cx));
                            }
                            viewer.open(path, window, cx);
                        }
                        FileKind::Model => viewer.reader.select_model(path),
                    },
                    Ok(Some(_)) => viewer.open_info(
                        window,
                        cx,
                        kind.title(),
                        format!("{} を選択してください。", kind.label()),
                    ),
                    Ok(None) => {}
                    Err(error) => viewer.open_info(window, cx, kind.title(), error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(windows)]
    fn pick_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.new(|cx| FilePicker::new(FileKind::Model, window, cx));
        cx.subscribe_in(&picker, window, move |viewer, picker, event, window, cx| {
            if !matches!(&viewer.dialog, Some(Dialog::FilePicker(active)) if active == picker) {
                return;
            }
            viewer.dialog = None;
            viewer.restore_dialog_focus(window, cx);
            if let PickerEvent::Open(path) = event {
                viewer.reader.select_model(path.clone());
            }
            cx.notify();
        })
        .detach();
        self.dialog = Some(Dialog::FilePicker(picker));
    }

    fn phase_label(&self) -> &'static str {
        match self.view.phase {
            Phase::ReadingImage if self.view.ocr_enabled => "読み取り中",
            Phase::Translating => "翻訳中",
            Phase::Ready => "完了",
            Phase::Paused if self.view.ocr_pending_language => "読み取り終了",
            Phase::Paused if self.view.ocr_enabled && !self.view.source.is_empty() => {
                "読み取り結果"
            }
            Phase::Paused => "自動翻訳オフ",
            Phase::Error if self.view.count > 0 => "翻訳エラー",
            _ => "",
        }
    }

    fn message(&self) -> SharedString {
        if !self.view.message.is_empty() {
            return self.view.message.to_string().into();
        }
        match self.view.phase {
            Phase::Idle => "PDFを開いてください。",
            Phase::Loading => "ページを読み込み中…",
            Phase::ReadingImage => "OCRで本文を読み取り中…",
            Phase::Empty => "このページには読み取れる本文がありません。",
            Phase::Password => "パスワードが必要です。",
            _ => "",
        }
        .into()
    }

    fn body(&self) -> &str {
        if self.view.ocr_enabled && self.view.translation.is_empty() {
            if self.view.phase == Phase::ReadingImage {
                return "ページ画像を読み取っています…";
            }
            if self.view.ocr_pending_language {
                return &self.view.message;
            }
            if self.view.phase == Phase::Paused {
                return &self.view.source;
            }
        }
        &self.view.translation
    }

    fn selection(&self) -> Option<Range<usize>> {
        let (a, b) = self.body_selection?;
        let text = self.body();
        let valid = |offset: usize| {
            let mut offset = offset.min(text.len());
            while !text.is_char_boundary(offset) {
                offset -= 1;
            }
            offset
        };
        let range = valid(a.min(b))..valid(a.max(b));
        (!range.is_empty()).then_some(range)
    }

    fn copy(&self, window: &Window, cx: &mut App) {
        let string = if self.comments.focused(window) {
            self.comments.copy(&self.view, window)
        } else if self.paper_focus.is_focused(window) || self.menu == Some(Menu::Paper) {
            self.copy_paper_selection()
        } else {
            self.selection()
                .map(|range| self.body()[range].to_owned())
                .unwrap_or_default()
        };
        if !string.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(string));
        }
    }

    fn open_info(
        &mut self,
        window: &mut Window,
        cx: &mut App,
        title: &'static str,
        text: impl Into<String>,
    ) {
        self.keyboard.info_scroll = ScrollHandle::new();
        self.keyboard.info.focus(window, cx);
        self.dialog = Some(Dialog::Info(title, text.into()));
    }

    fn read_notice(filename: &str) -> String {
        pdf_reader::app_directory()
            .ok()
            .and_then(|path| std::fs::read_to_string(path.join(filename)).ok())
            .unwrap_or_else(|| format!("配布ZIPにある {filename} を参照してください。"))
    }

    fn command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self.file_dialog_open {
            return;
        }
        self.close_menu(window, cx);
        if matches!(command, Command::Copy | Command::SelectAll)
            && !self.comments.focused(window)
            && !self.body_focus.is_focused(window)
            && !self.paper_focus.is_focused(window)
        {
            self.restore_reading_focus(window, cx);
        }
        if self.dialog.is_none() {
            self.keyboard.restore = window.focused(cx);
        }
        match command {
            Command::Open => self.pick_file(FileKind::Pdf, window, cx),
            Command::ShowRecent => self.show_menu(Menu::Recent, false, window, cx),
            Command::Recent(path) => self.open(path, window, cx),
            Command::Close => {
                self.save_position();
                self.reader.close();
                self.path = None;
                self.search_visible = false;
                self.keyboard.open.focus(window, cx);
                window.set_window_title(TITLE);
            }
            Command::Quit => cx.quit(),
            Command::Prev => self.navigate(self.view.page.saturating_sub(1), window, cx),
            Command::Next => self.navigate(self.view.page.saturating_add(1), window, cx),
            Command::Copy => self.copy(window, cx),
            Command::CopySource => if !self.view.source.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(self.view.source.to_string()));
            },
            Command::SelectAll => if self.comments.focused(window) {
                self.comments.select_all(&self.view, window);
            } else if self.paper_focus.is_focused(window) {
                self.select_paper_text(0, self.view.source.len());
            } else {
                self.body_selection = Some((0, self.body().len()));
            },
            Command::Find => {
                if self.view.count > 0 {
                    self.search_visible = true;
                    self.search.focus_handle(cx).focus(window, cx);
                }
            }
            Command::FindBack | Command::FindNext => {
                let query = self.search.read(cx).value().to_string();
                if !query.trim().is_empty() {
                    self.save_position();
                    self.reader.find_matching(query, matches!(command, Command::FindBack), self.match_case);
                }
            }
            Command::HideFind => {
                self.reader.cancel_find();
                self.search_visible = false;
                self.paper_focus.focus(window, cx);
            }
            Command::MatchCase => self.match_case = !self.match_case,
            Command::ZoomIn => self.step_zoom(1.25),
            Command::ZoomOut => self.step_zoom(0.8),
            Command::Zoom(zoom) => self.set_zoom(zoom),
            Command::Rotate(degrees) => {
                self.paper.rotate(degrees);
                self.reader.rotation(self.paper.angle);
            }
            Command::EqualPanes => self.split = 0.5,
            Command::TextSize => {
                self.dialog = Some(Dialog::TextSize);
                let value = self.font_points.to_string();
                self.font_input.update(cx, |input, cx| { input.set(value, cx); input.focus_handle(cx).focus(window, cx); });
            }
            Command::PageNumber => if self.view.count > 0 {
                self.page.focus_handle(cx).focus(window, cx);
                self.page.update(cx, |input, cx| input.select_contents(cx));
            },
            Command::Auto => {
                profiling::scope!("Viewer::toggle automatic translation");
                self.automatic = !self.automatic;
                self.reader.translation_options(self.automatic, self.easy);
            }
            Command::Style(easy) => {
                self.easy = easy;
                self.reader.translation_options(self.automatic, easy);
            }
            Command::PickModel => self.pick_file(FileKind::Model, window, cx),
            Command::Ocr => if self.view.count > 0 {
                self.reader.image_reading(!self.view.ocr_enabled);
            },
            Command::OcrLanguage(tag) => {
                self.language_choice = tag;
                self.reader.ocr_language(&self.language_choice);
            }
            Command::Help => self.open_info(window, cx, "操作方法",
                format!("PDFを開くか、画面へドロップしてください。左に原文、右に現在ページの日本語訳を表示します。\n\n原文と訳文を選択してコピーできます。{SHORTCUT}FでPDF内を検索します。原文の上で{SHORTCUT}ホイールを使うと倍率を調整できます。\n\nTab／Shift+Tab で移動、Enter／Space で実行、Esc で閉じます。F10 でメニューへ移動し、矢印で項目を選べます。\nF6 で原文と訳文を切り替えます。上下キーでスクロール、原文の左右キーでページ移動、Alt+左右キーで横スクロール、Shift+左右キーで範囲を選択します。左右の境界では左右キーで幅を変更できます。")),
            Command::Diagnostics => self.open_info(window, cx, "診断情報", self.reader.diagnostics(if cfg!(windows) { "Windows / GPUI" } else { "macOS arm64 / GPUI" })),
            Command::Licenses => self.open_info(window, cx, "ライセンス", Self::read_notice("THIRD_PARTY_NOTICES.txt")),
            Command::ModelLicense => self.open_info(window, cx, "PLaMoコミュニティライセンス契約", Self::read_notice("PLaMo-Community-ja.txt")),
            Command::About => self.open_info(window, cx, "このアプリについて",
                concat!("Offline PDF Translator ", env!("CARGO_PKG_VERSION"), "\n\nBuilt with PLaMo")),
            Command::AcceptDialog => match self.dialog.take() {
                Some(Dialog::Password) => if let Some(path) = self.path.clone() {
                    let password = self.password.read(cx).value().to_owned();
                    self.password.update(cx, |input, cx| input.set("", cx));
                    self.reader.open(path, password);
                    self.paper_focus.focus(window, cx);
                },
                Some(Dialog::TextSize) => {
                    if let Ok(value) = self.font_input.read(cx).value().trim().parse::<f32>()
                        && value.is_finite() {
                        self.font_points = value.clamp(4., 200.);
                    }
                    self.body_focus.focus(window, cx);
                }
                _ => {}
            },
            Command::DismissDialog => {
                if matches!(self.dialog.take(), Some(Dialog::Password)) {
                    self.password.update(cx, |input, cx| input.set("", cx));
                    self.reader.close();
                    self.path = None;
                }
                self.restore_dialog_focus(window, cx);
            }
        }
        cx.notify();
    }

    fn restore_dialog_focus(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(previous) = self.keyboard.restore.take() {
            previous.focus(window, cx);
        } else {
            self.restore_reading_focus(window, cx);
        }
    }

    fn set_zoom(&mut self, mode: Zoom) {
        self.paper.zoom = mode;
        self.paper.scroll_to(point(px(0.), px(0.)));
    }

    fn step_zoom(&mut self, step: f32) {
        let scale = self.paper.magnification() / 75.;
        self.set_zoom(Zoom::Manual((scale * step).clamp(0.0666667, 21.33333)));
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.file_dialog_open {
            return;
        }
        #[cfg(windows)]
        if matches!(self.dialog, Some(Dialog::FilePicker(_))) {
            return;
        }
        if self.navigation_key(event, window, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        let editing = [
            &self.page,
            &self.zoom,
            &self.search,
            &self.password,
            &self.font_input,
        ]
        .into_iter()
        .any(|field| field.read(cx).is_focused(window));
        if key == "escape" {
            if self.dialog.is_some() {
                self.command(Command::DismissDialog, window, cx);
            } else if self.search_visible {
                self.command(Command::HideFind, window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if key == "enter" || key == "return" {
            if self.dialog.is_some() && editing {
                self.command(Command::AcceptDialog, window, cx);
            } else if self.page.read(cx).is_focused(window) {
                if let Ok(page) = self.page.read(cx).value().trim().parse() {
                    self.navigate(page, window, cx);
                }
                let page = self.view.page.to_string();
                self.page.update(cx, |input, cx| input.set(page, cx));
                self.paper_focus.focus(window, cx);
            } else if self.zoom.read(cx).is_focused(window) {
                if let Ok(value) = self
                    .zoom
                    .read(cx)
                    .value()
                    .trim()
                    .trim_end_matches('%')
                    .trim()
                    .parse::<f32>()
                    && value.is_finite()
                {
                    self.set_zoom(Zoom::Manual(value.clamp(5., 1600.) / 75.));
                }
                self.paper_focus.focus(window, cx);
            } else if self.search.read(cx).is_focused(window) {
                self.command(
                    if mods.shift {
                        Command::FindBack
                    } else {
                        Command::FindNext
                    },
                    window,
                    cx,
                );
            } else {
                return;
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.dialog.is_some() {
            return;
        }
        if !editing && self.paper_focus.is_focused(window) {
            if key == "space" {
                self.space = true;
            }
            let distance = match key {
                "up" => -40.,
                "down" => 40.,
                "pageup" => -280.,
                "pagedown" => 280.,
                _ => 0.,
            };
            if distance != 0. {
                self.paper
                    .scroll_to(self.paper.pan + point(px(0.), px(distance)));
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        let command = if mods.secondary(cx) {
            match key {
                "o" => Command::Open,
                "w" => Command::Close,
                "q" => Command::Quit,
                "f" => Command::Find,
                "0" => Command::Zoom(Zoom::Page),
                "+" | "=" if self.view.count > 0 => Command::ZoomIn,
                "-" if self.view.count > 0 => Command::ZoomOut,
                "g" => Command::PageNumber,
                "[" => Command::Prev,
                "]" => Command::Next,
                "," => Command::PickModel,
                "c" if !editing => Command::Copy,
                "a" if !editing => Command::SelectAll,
                _ => return,
            }
        } else {
            match key {
                "f3" => {
                    if mods.shift {
                        Command::FindBack
                    } else {
                        Command::FindNext
                    }
                }
                "left" if self.paper_focus.is_focused(window) => Command::Prev,
                "right" if self.paper_focus.is_focused(window) => Command::Next,
                _ => return,
            }
        };
        self.command(command, window, cx);
        cx.stop_propagation();
    }

    fn button(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        cmd: Command,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let label = label.into();
        let mut control = div().id(id).role(Role::Button);
        let name = match id {
            "find-prev" => "前の検索結果",
            "find-next" => "次の検索結果",
            "find-close" => "検索を閉じる",
            "find-case" => {
                control = control
                    .role(Role::CheckBox)
                    .aria_toggled(self.match_case.into());
                "英字の大文字・小文字を区別"
            }
            "previous-page" => "前のページ",
            "next-page" => "次のページ",
            "zoom-out" => "原文を縮小",
            "zoom-in" => "原文を拡大",
            "page-disabled" => "ページ番号",
            "zoom-disabled" => "原文の倍率",
            "open" => {
                control = control
                    .track_focus(&self.keyboard.open)
                    .aria_keyshortcuts(format!("{SHORTCUT}O"));
                "PDFを開く"
            }
            _ => label.as_ref(),
        };
        let colors = self.colors;
        control
            .aria_label(name.to_owned())
            .keyboard_button(colors, enabled)
            .flex_shrink_0()
            .h(px(30.))
            .px(px(10.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(colors.border))
            .bg(rgb(if enabled {
                colors.surface
            } else {
                colors.background
            }))
            .text_color(rgb(if enabled { colors.ink } else { colors.muted }))
            .when(enabled, |div| {
                div.hover(move |d| d.bg(rgb(colors.hover)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |viewer, _, window, cx| {
                        viewer.command(cmd.clone(), window, cx)
                    }))
            })
            .child(label)
    }

    fn menu_root(
        &self,
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        menu: Menu,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let text = text.into();
        let expanded =
            self.menu == Some(menu) || menu == Menu::File && self.menu == Some(Menu::Recent);
        let colors = self.colors;
        let label = match menu {
            Menu::Zoom => format!("原文の表示方法 {}", text.trim_end_matches('⌄').trim()),
            Menu::Ocr => format!("読み取り言語 {}", text.trim_end_matches('⌄').trim()),
            _ => text.to_string(),
        };
        div()
            .id(id)
            .role(if menu.bar_index().is_some() {
                Role::MenuItem
            } else {
                Role::Button
            })
            .aria_label(label)
            .aria_expanded(expanded)
            .on_a11y_action(AccessibleAction::Expand, {
                let viewer = cx.entity();
                move |_, window, cx| viewer.update(cx, |v, cx| v.show_menu(menu, false, window, cx))
            })
            .on_a11y_action(AccessibleAction::Collapse, {
                let viewer = cx.entity();
                move |_, window, cx| viewer.update(cx, |v, cx| v.close_menu(window, cx))
            })
            .track_focus(menu.focus(&self.keyboard))
            .focus_ring(colors)
            .relative()
            .flex()
            .items_center()
            .px(px(12.))
            .h(px(32.))
            .rounded(px(4.))
            .hover(move |d| d.bg(rgb(colors.hover)))
            .when(expanded, |div| div.bg(rgb(colors.hover)).underline())
            .on_click(cx.listener(move |viewer, _, window, cx| {
                if expanded {
                    viewer.close_menu(window, cx);
                } else {
                    viewer.show_menu(menu, false, window, cx);
                }
            }))
            .child(text)
    }

    fn menu_rows(&self, menu: Menu) -> Vec<(String, String, Command, bool)> {
        let active = self.view.count > 0;
        let mut rows: Vec<(String, String, Command, bool)> = Vec::new();
        let mut add = |label: &str, shortcut: &str, command: Command, enabled: bool| {
            rows.push((
                label.to_owned(),
                shortcut.replace("Ctrl+", SHORTCUT),
                command,
                enabled,
            ));
        };
        match menu {
            Menu::File => {
                add("PDFを開く…", "Ctrl+O", Command::Open, true);
                if !self.recent.is_empty() {
                    add("この起動中に開いたPDF", "›", Command::ShowRecent, true);
                }
                add("文書を閉じる", "Ctrl+W", Command::Close, active);
                add("終了", "Ctrl+Q", Command::Quit, true);
            }
            Menu::Recent => {
                for path in &self.recent {
                    let label = path
                        .file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy();
                    add(&label, "", Command::Recent(path.clone()), true);
                }
            }
            Menu::Selection | Menu::Paper => {
                add("コピー", "Ctrl+C", Command::Copy, active);
                add("全選択", "Ctrl+A", Command::SelectAll, active);
                add("ページの原文をコピー", "", Command::CopySource, active);
                if menu == Menu::Selection {
                    add("PDF内を検索…", "Ctrl+F", Command::Find, active);
                    add("次の検索結果", "F3", Command::FindNext, active);
                    add("前の検索結果", "Shift+F3", Command::FindBack, active);
                }
            }
            Menu::View => {
                add("幅に合わせる", "", Command::Zoom(Zoom::Width), active);
                add("ページ全体", "Ctrl+0", Command::Zoom(Zoom::Page), active);
                add("左回転", "", Command::Rotate(-90), active);
                add("右回転", "", Command::Rotate(90), active);
                add("左右を均等にする", "", Command::EqualPanes, true);
                add("訳文の文字サイズ…", "", Command::TextSize, true);
                add("ページ番号へ", "Ctrl+G", Command::PageNumber, active);
                add("前のページ", "Ctrl+[", Command::Prev, self.view.page > 1);
                add(
                    "次のページ",
                    "Ctrl+]",
                    Command::Next,
                    self.view.page < self.view.count,
                );
            }
            Menu::Translation => {
                add(
                    "現在ページを自動翻訳",
                    if self.automatic { "✓" } else { "" },
                    Command::Auto,
                    true,
                );
                add(
                    "標準文体",
                    if self.easy { "" } else { "●" },
                    Command::Style(false),
                    true,
                );
                add(
                    "やさしい文体",
                    if self.easy { "●" } else { "" },
                    Command::Style(true),
                    true,
                );
            }
            Menu::Model => add("モデルを選択…", "Ctrl+,", Command::PickModel, true),
            Menu::Help => {
                add("操作方法", "", Command::Help, true);
                add("診断情報をコピー…", "", Command::Diagnostics, true);
                add("ライセンス…", "", Command::Licenses, true);
                add("このアプリについて", "", Command::About, true);
            }
            Menu::Zoom => {
                add("ページ全体", "", Command::Zoom(Zoom::Page), true);
                add("幅に合わせる", "", Command::Zoom(Zoom::Width), true);
                add(
                    "倍率指定",
                    "",
                    Command::Zoom(Zoom::Manual(self.paper.magnification() / 75.)),
                    true,
                );
            }
            Menu::Ocr => {
                add(
                    "自動判定",
                    if self.language_choice.is_empty() {
                        "✓"
                    } else {
                        ""
                    },
                    Command::OcrLanguage(String::new()),
                    true,
                );
                for (tag, label) in &self.languages {
                    add(
                        label,
                        if self.language_choice == *tag {
                            "✓"
                        } else {
                            ""
                        },
                        Command::OcrLanguage(tag.clone()),
                        true,
                    );
                }
            }
        }
        rows
    }

    fn menu_contents(&self, menu: Menu, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.menu_rows(menu);
        let colors = self.colors;
        let panel = div()
            .id("menu-scroll")
            .role(Role::Menu)
            .a11y_synthetic_children(|tree| tree.parent_node().set_clips_children())
            .aria_label(match menu {
                Menu::Recent => "この起動中に開いたPDF",
                Menu::Zoom => "原文の表示方法",
                Menu::Ocr => "読み取り言語",
                Menu::Paper => "原文の操作",
                _ => keyboard::MENUS[menu.bar_index().unwrap()].1,
            })
            .track_focus(&self.keyboard.popup)
            .track_scroll(&self.keyboard.scroll)
            .occlude()
            .overflow_y_scroll()
            .max_h(px(350.))
            .bg(rgb(colors.surface))
            .rounded(px(7.))
            .border_1()
            .border_color(rgb(colors.border))
            .shadow_md()
            .p(px(4.))
            .min_w(px(226.))
            .max_w(px(440.))
            .text_size(px(14.))
            .children(rows.into_iter().enumerate().map(
                |(i, (label, shortcut, action, enabled))| {
                    let state = match &action {
                        Command::Auto => Some(self.automatic),
                        Command::Style(easy) => Some(*easy == self.easy),
                        Command::OcrLanguage(tag) => Some(*tag == self.language_choice),
                        Command::Zoom(zoom) => Some(*zoom == self.paper.zoom),
                        _ => None,
                    };
                    let current = enabled && self.keyboard.item == i;
                    let shortcut = if state == Some(true) && shortcut.is_empty() {
                        "✓".to_owned()
                    } else {
                        shortcut
                    };
                    div()
                        .id(("menu-item", i))
                        .role(if state.is_some() {
                            Role::MenuItemCheckBox
                        } else {
                            Role::MenuItem
                        })
                        .aria_label(label.clone())
                        .when_some(state, |d, on| d.aria_toggled(on.into()))
                        .when(matches!(action, Command::ShowRecent), |d| {
                            let viewer = cx.entity();
                            d.aria_expanded(false).on_a11y_action(
                                AccessibleAction::Expand,
                                move |_, window, cx| {
                                    viewer.update(cx, |v, cx| {
                                        v.show_menu(Menu::Recent, false, window, cx)
                                    });
                                },
                            )
                        })
                        .when(shortcut.contains('+') || shortcut == "F3", |d| {
                            d.aria_keyshortcuts(shortcut.clone())
                        })
                        .when(!enabled, |d| {
                            d.disabled_action()
                                .border_1()
                                .border_color(rgb(colors.border))
                        })
                        .when(current, |d| {
                            d.aria_active_descendant()
                                .border_2()
                                .border_color(rgb(colors.accent))
                                .bg(rgb(colors.hover))
                        })
                        .flex_shrink_0()
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(px(4.))
                        .flex()
                        .justify_between()
                        .gap(px(15.))
                        .items_center()
                        .text_color(rgb(if enabled { colors.ink } else { colors.muted }))
                        .when(enabled, |d| {
                            d.cursor_pointer()
                                .hover(move |h| h.bg(rgb(colors.hover)))
                                .on_click(cx.listener(move |viewer, _, window, cx| {
                                    cx.stop_propagation();
                                    viewer.command(action.clone(), window, cx);
                                }))
                        })
                        .child(div().truncate().child(label))
                        .child(
                            div()
                                .text_color(rgb(self.colors.muted))
                                .text_size(px(12.))
                                .child(shortcut),
                        )
                },
            ));
        panel.into_any_element()
    }

    fn menu_popup(&self, menu: Menu, right: bool, cx: &mut Context<Self>) -> AnyElement {
        deferred(
            div()
                .absolute()
                .top_full()
                .pt(px(2.))
                .when(right, |d| d.right_0())
                .when(!right, |d| d.left_0())
                .child(
                    anchored()
                        .snap_to_window()
                        .child(self.menu_contents(menu, cx)),
                ),
        )
        .with_priority(1)
        .into_any_element()
    }

    fn menu_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let menus = keyboard::MENUS;
        div()
            .id("main-menus")
            .role(Role::MenuBar)
            .aria_label("メインメニュー")
            .aria_keyshortcuts("F10")
            .min_h(px(36.))
            .flex_wrap()
            .flex_shrink_0()
            .flex()
            .items_center()
            .pl(px(7.))
            .children(menus.into_iter().enumerate().map(|(i, (menu, label))| {
                let active = self.menu == Some(menu)
                    || menu == Menu::File && self.menu == Some(Menu::Recent);
                let popup = self
                    .menu
                    .filter(|_| active)
                    .map(|menu| self.menu_popup(menu, false, cx));
                self.menu_root(("menu", i), label, menu, cx).children(popup)
            }))
            .into_any_element()
    }

    fn search_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .min_h(px(39.))
            .flex_wrap()
            .flex_shrink_0()
            .px(px(8.))
            .flex()
            .gap(px(5.))
            .items_center()
            .child(div().w(px(180.)).child(self.search.clone()))
            .child(self.button("find-prev", "前へ", Command::FindBack, true, cx))
            .child(self.button("find-next", "次へ", Command::FindNext, true, cx))
            .child(self.button(
                "find-case",
                if self.match_case {
                    "☑ 英字の大文字・小文字を区別"
                } else {
                    "☐ 英字の大文字・小文字を区別"
                },
                Command::MatchCase,
                true,
                cx,
            ))
            .child(self.button("find-close", "×", Command::HideFind, true, cx))
            .into_any_element()
    }

    fn paper_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.view.count != 0;
        let preset = match self.paper.zoom {
            Zoom::Page => "ページ全体",
            Zoom::Width => "幅に合わせる",
            Zoom::Manual(_) => "倍率指定",
        };
        let popup = (self.menu == Some(Menu::Zoom)).then(|| self.menu_popup(Menu::Zoom, false, cx));
        let zoom_menu = if active {
            self.menu_root("zoom-menu", format!("{preset}  ⌄"), Menu::Zoom, cx)
                .children(popup)
                .into_any_element()
        } else {
            div()
                .px(px(12.))
                .flex()
                .items_center()
                .id("zoom-menu-disabled")
                .role(Role::Button)
                .aria_label(format!("原文の表示方法 {preset}"))
                .disabled_action()
                .child(format!("{preset}  ⌄"))
                .into_any_element()
        };
        div()
            .min_h(px(42.))
            .flex_wrap()
            .flex_shrink_0()
            .flex()
            .items_center()
            .px(px(8.))
            .gap(px(6.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("原文"))
            .child(div().text_color(rgb(self.colors.muted)).child("—"))
            .child(
                div()
                    .w(px(58.))
                    .flex_shrink_0()
                    .when(active, |d| d.child(self.page.clone()))
                    .when(!active, |d| {
                        d.child(self.button("page-disabled", "1", Command::PageNumber, false, cx))
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .child(format!("/ {} ページ", self.view.count.max(1))),
            )
            .child(
                self.button("zoom-out", "−", Command::ZoomOut, active, cx)
                    .w(px(28.))
                    .px_0(),
            )
            .child(
                div()
                    .w(px(78.))
                    .flex_shrink_0()
                    .when(active, |d| d.child(self.zoom.clone()))
                    .when(!active, |d| {
                        d.child(self.button("zoom-disabled", "100%", Command::ZoomIn, false, cx))
                    }),
            )
            .child(
                self.button("zoom-in", "+", Command::ZoomIn, active, cx)
                    .w(px(28.))
                    .px_0(),
            )
            .child(
                div()
                    .h(px(30.))
                    .flex_shrink_0()
                    .flex()
                    .rounded(px(4.))
                    .items_center()
                    .border_1()
                    .border_color(rgb(self.colors.border))
                    .bg(rgb(self.colors.surface))
                    .text_color(rgb(if active {
                        self.colors.ink
                    } else {
                        self.colors.muted
                    }))
                    .child(zoom_menu),
            )
            .into_any_element()
    }

    fn translation_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.view.ocr_enabled;
        let lang = self
            .languages
            .iter()
            .find(|(tag, _)| tag == &self.language_choice)
            .map_or("自動判定", |(_, name)| name.as_str());
        let popup = (self.menu == Some(Menu::Ocr)).then(|| self.menu_popup(Menu::Ocr, true, cx));
        div()
            .min_h(px(42.))
            .flex_shrink_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(7.))
            .px(px(8.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("訳文"))
            .when(!self.phase_label().is_empty(), |d| {
                d.child(
                    div()
                        .text_color(rgb(self.colors.muted))
                        .child(format!("— {}", self.phase_label())),
                )
            })
            .child(div().flex_1())
            .when(active, |d| {
                d.child(
                    self.menu_root("ocr-lang", format!("{lang}  ⌄"), Menu::Ocr, cx)
                        .border_1()
                        .border_color(rgb(self.colors.border))
                        .bg(rgb(self.colors.surface))
                        .h(px(28.))
                        .children(popup),
                )
            })
            .when(self.view.count > 0, |d| {
                d.child(
                    div()
                        .id("ocr-toggle")
                        .role(Role::Switch)
                        .aria_label("画像から読み取り (OCR)")
                        .aria_toggled(active.into())
                        .keyboard_button(self.colors, true)
                        .h(px(30.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .on_click(cx.listener(|v, _, w, cx| v.command(Command::Ocr, w, cx)))
                        .child(
                            div()
                                .w(px(37.))
                                .h(px(19.))
                                .rounded_full()
                                .border_1()
                                .flex()
                                .items_center()
                                .p(px(3.))
                                .border_color(rgb(self.colors.ink))
                                .bg(rgb(if active {
                                    self.colors.accent
                                } else {
                                    self.colors.background
                                }))
                                .when(active, |d| d.justify_end())
                                .child(div().size(px(11.)).rounded_full().bg(rgb(if active {
                                    self.colors.on_accent
                                } else {
                                    self.colors.muted
                                }))),
                        )
                        .child("画像から読み取り (OCR)"),
                )
            })
            .into_any_element()
    }

    fn paper_hit(&self, point: Point<Pixels>, near: bool) -> Option<usize> {
        let (x, y) = self.paper.projection()?.to_pdf(point);
        self.reader.hit_test(x, y, near)
    }

    fn paper_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some((start, pan)) = self.paper.pan_start {
            self.paper.scroll_to(pan + start - event.position);
        } else if self.paper.selecting {
            if let Some((start, _)) = self.paper.selection
                && let Some(end) = self.paper_hit(event.position, false)
            {
                self.paper.selection = Some((start, end));
            }
        } else {
            return;
        }
        cx.notify();
    }

    fn paper_text_range(&self) -> Option<(usize, usize)> {
        self.paper_text_selection.or_else(|| {
            self.paper
                .selection
                .filter(|_| self.reader.source_has_selection_geometry(&self.view.source))
        })
    }

    fn select_paper_text(&mut self, anchor: usize, focus: usize) {
        self.paper.selection = None;
        self.paper.selecting = false;
        self.paper_text_selection = Some((anchor, focus));
    }

    fn copy_paper_selection(&self) -> String {
        if let Some((a, b)) = self.paper_text_selection {
            self.view
                .source
                .get(a.min(b)..a.max(b))
                .unwrap_or_default()
                .to_owned()
        } else {
            self.paper
                .selection
                .map(|(a, b)| self.reader.selection_text(a, b))
                .unwrap_or_default()
        }
    }

    fn paper_body(&self, accessible: bool, cx: &mut Context<Self>) -> AnyElement {
        let marks = self
            .paper
            .selection
            .or_else(|| {
                self.paper_text_selection
                    .filter(|_| self.reader.source_has_selection_geometry(&self.view.source))
            })
            .map(|(a, b)| self.reader.selection_rects(a, b))
            .unwrap_or_default();
        let prev = self.button("previous-page", "‹", Command::Prev, self.view.page > 1, cx);
        let next = self.button(
            "next-page",
            "›",
            Command::Next,
            self.view.page < self.view.count,
            cx,
        );
        let entity = cx.entity();
        let source = self.view.source.clone();
        let body = div()
            .id("paper")
            .role(Role::Document)
            .aria_label(if self.view.count == 0 {
                self.message().to_string()
            } else {
                format!("原文 {} / {} ページ", self.view.page, self.view.count)
            })
            .aria_description("左右キーでページを移動、上下キーでスクロール、F6で訳文へ移動")
            .focus_ring(self.colors)
            .when(accessible, |d| {
                with_text(
                    d,
                    source.clone(),
                    self.paper_text_range().or(Some((0, 0))),
                    true,
                    move |a, b, window, cx| {
                        entity.update(cx, |v, cx| {
                            if std::sync::Arc::ptr_eq(&source, &v.view.source) {
                                v.select_paper_text(a, b);
                                v.paper_focus.focus(window, cx);
                                cx.notify();
                            }
                        });
                    },
                )
            })
            .relative()
            .flex_1()
            .h_full()
            .min_w(px(0.))
            .bg(rgb(self.colors.paper))
            .overflow_hidden()
            .track_focus(&self.paper_focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, e: &MouseDownEvent, window, cx| {
                    v.paper_focus.focus(window, cx);
                    v.menu = None;
                    if v.space {
                        v.paper.pan_start = Some((e.position, v.paper.pan));
                    } else {
                        v.paper_text_selection = None;
                        v.paper.selection =
                            v.paper_hit(e.position, true).map(|start| (start, start));
                        v.paper.selecting = v.paper.selection.is_some();
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|v, e: &MouseDownEvent, _, _| {
                    v.paper.pan_start = Some((e.position, v.paper.pan));
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|v, e: &MouseDownEvent, w, cx| {
                    if v.paper.ready() {
                        v.paper_focus.focus(w, cx);
                        v.paper_menu_position = e.position;
                        v.show_menu(Menu::Paper, false, w, cx);
                        cx.notify();
                    }
                }),
            )
            .on_scroll(cx.listener(|v, e: &ScrollEvent, _, cx| {
                profiling::scope!("Viewer::scroll PDF");
                if v.paper.ready() {
                    let delta = e.delta.pixel_delta(px(38.));
                    if e.modifiers.secondary(cx) && delta.y != px(0.) {
                        v.step_zoom(if delta.y > px(0.) { 1.125 } else { 1. / 1.125 });
                    } else {
                        let delta = if e.modifiers.shift {
                            point(delta.y, delta.x)
                        } else {
                            delta
                        };
                        v.paper.scroll_to(v.paper.pan - delta);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(self.paper.surface(
                marks,
                self.comments.anchors(&self.view),
                self.colors.high_contrast,
            ))
            .when_some(self.paper.render_error(), |d, reason| {
                d.child(
                    div()
                        .id("paper-error")
                        .role(Role::Alert)
                        .aria_label(reason.clone())
                        .child(reason),
                )
            })
            .when(!self.paper.ready(), |d| {
                d.flex().items_center().justify_center().child(
                    div()
                        .text_color(rgb(self.colors.muted))
                        .child(self.message()),
                )
            });
        div()
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap(px(3.))
            .px(px(3.))
            .child(prev.w(px(18.)).h(px(44.)).px_0().text_size(px(19.)))
            .child(body)
            .child(next.w(px(18.)).h(px(44.)).px_0().text_size(px(19.)))
            .into_any_element()
    }
    fn translation_body(&mut self, accessible: bool, cx: &mut Context<Self>) -> AnyElement {
        if self.view.count == 0 {
            return div().flex_1().min_h(px(0.)).flex().items_center().justify_center().px(px(24.))
                .child(div().flex().flex_col().items_center().text_center().gap(px(16.))
                    .child(div().id("model-attribution").role(Role::Label).aria_value("Built with PLaMo").font_weight(FontWeight::SEMIBOLD).text_size(px(24.)).child("Built with PLaMo"))
                    .child(div().id("model-description").role(Role::Label).aria_value("このアプリは株式会社Preferred Networksが提供するPLaMo-3-translate-0.8b-GGUFを利用しています").max_w(px(420.)).child(
                        "このアプリは株式会社Preferred Networksが提供するPLaMo-3-translate-0.8b-GGUFを利用しています"))
                    .child(div().id("model-license").role(Role::Button).aria_label("PLaMoコミュニティライセンス契約").keyboard_button(self.colors, true).underline().text_color(rgb(self.colors.accent)).cursor_pointer()
                        .hover(|d| d.underline())
                        .on_click(cx.listener(|v, _, w, cx| v.command(Command::ModelLicense, w, cx)))
                        .child("PLaMoコミュニティライセンス契約"))).into_any_element();
        }
        let selection = self
            .selection()
            .map(|range| (range, self.colors.highlight()));
        let content: SharedString = self.body().to_owned().into();
        let text = StyledText::new(content.clone()).with_highlights(selection);
        let entity = cx.entity();
        #[cfg(all(windows, feature = "bench-support"))]
        benchmark::text_in_frame(&self.view);
        self.body_layout = text.layout().clone();
        div()
            .id("translation-body")
            .role(Role::Document)
            .aria_label(format!(
                "{} {} ページ",
                if self.view.ocr_enabled && self.view.translation.is_empty() {
                    "読み取り結果"
                } else {
                    "日本語訳"
                },
                self.view.page
            ))
            .aria_description("上下キーでスクロール、F6で原文へ移動")
            .focus_ring(self.colors)
            .when(accessible, |d| {
                with_text(
                    d,
                    content.clone(),
                    self.body_selection.or(Some((0, 0))),
                    true,
                    move |a, b, window, cx| {
                        entity.update(cx, |v, cx| {
                            if v.body() == content.as_ref() {
                                v.body_selection = Some((a, b));
                                v.body_focus.focus(window, cx);
                                cx.notify();
                            }
                        });
                    },
                )
            })
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.body_scroll)
            .track_focus(&self.body_focus)
            .px(px(12.))
            .py(px(6.))
            .text_size(px(self.font_points * 4. / 3.))
            .line_height(px(self.font_points * 1.86))
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, e: &MouseDownEvent, window, cx| {
                    v.body_focus.focus(window, cx);
                    v.menu = None;
                    let index = v
                        .body_layout
                        .index_for_position(e.position)
                        .unwrap_or_else(|nearest| nearest);
                    v.body_selection = Some((index, index));
                    v.body_dragging = true;
                    cx.notify();
                }),
            )
            .child(text)
            .into_any_element()
    }

    fn dialog_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (title, body, editor, close) = match self.dialog.as_ref()? {
            #[cfg(windows)]
            Dialog::FilePicker(picker) => return Some(Self::modal(picker.clone())),
            Dialog::Info(title, body) => (*title, body.clone(), None, "閉じる"),
            Dialog::Password => (
                "PDFのパスワード",
                "パスワードを入力してください。".to_owned(),
                Some(self.password.clone()),
                "キャンセル",
            ),
            Dialog::TextSize => (
                "訳文の文字サイズ",
                "文字サイズ (pt)".to_owned(),
                Some(self.font_input.clone()),
                "キャンセル",
            ),
        };
        let copy = (title == "診断情報").then(|| {
            let value = body.clone();
            div()
                .id("copy-diagnostics")
                .role(Role::Button)
                .aria_label("診断情報をコピー")
                .keyboard_button(self.colors, true)
                .h(px(30.))
                .px(px(12.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .border_1()
                .border_color(rgb(self.colors.border))
                .bg(rgb(self.colors.surface))
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(value.clone()))
                })
                .child("コピー")
        });
        let confirm = editor.as_ref().map(|_| {
            self.button("dialog-ok", "OK", Command::AcceptDialog, true, cx)
                .font_weight(FontWeight::BOLD)
        });
        let panel = div()
            .id("dialog")
            .role(Role::Dialog)
            .aria_label(title)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .w(px(480.))
            .max_w(relative(0.9))
            .max_h(relative(0.88))
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(self.colors.border))
            .shadow_lg()
            .bg(rgb(self.colors.surface))
            .child(
                div()
                    .px(px(24.))
                    .pt(px(21.))
                    .pb(px(10.))
                    .text_size(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                div()
                    .id("dialog-body")
                    .when(editor.is_none(), |d| {
                        d.role(Role::Label)
                            .aria_value(body.clone())
                            .track_focus(&self.keyboard.info)
                            .focus_ring(self.colors)
                            .track_scroll(&self.keyboard.info_scroll)
                    })
                    .when(editor.is_some(), |d| {
                        d.role(Role::Group).aria_label(body.clone())
                    })
                    .px(px(24.))
                    .pb(px(16.))
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .child(body)
                    .children(editor),
            )
            .child(
                div()
                    .p(px(14.))
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(rgb(self.colors.border))
                    .bg(rgb(self.colors.background))
                    .children(copy)
                    .children(confirm)
                    .child(
                        self.button("dialog-close", close, Command::DismissDialog, true, cx)
                            .track_focus(&self.keyboard.close),
                    ),
            );
        Some(Self::modal(panel))
    }

    fn modal(panel: impl IntoElement) -> AnyElement {
        deferred(
            div()
                .id("overlay")
                .absolute()
                .inset_0()
                .bg(rgba(0x00000053))
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .child(panel),
        )
        .into_any_element()
    }

    fn footer(&self) -> AnyElement {
        let cpu = self
            .cpu
            .map_or_else(|| "CPU: —".to_owned(), |value| format!("CPU: {value}%"));
        let phase = self.phase_label();
        let message = self.message();
        let done = match self.view.phase {
            Phase::Ready => "完了",
            Phase::Translating => "翻訳中",
            _ => phase,
        };
        let message = if !self.view.search_rects.is_empty() && message.is_empty() {
            format!("検索結果　{} / {} ページ", self.view.page, self.view.count).into()
        } else if self.view.count > 0 && message.is_empty() {
            format!("{} / {} ページ", self.view.page, self.view.count).into()
        } else {
            message
        };
        div()
            .min_h(px(26.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(16.))
            .px(px(8.))
            .child(
                div()
                    .id("reading-status")
                    .live_status(format!("{message} {done}").trim().to_owned())
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .child(message),
            )
            .child(
                div()
                    .id("cpu")
                    .role(Role::Meter)
                    .aria_label("CPU 使用率（%）")
                    .aria_min_numeric_value(0.)
                    .aria_max_numeric_value(100.)
                    .when_some(self.cpu, |d, value| d.aria_numeric_value(value as f64))
                    .when(self.cpu.is_none(), |d| d.aria_description("計測中"))
                    .w(px(84.))
                    .flex_shrink_0()
                    .child(cpu),
            )
            .when(!done.is_empty(), |d| {
                d.child(div().flex_shrink_0().child(done))
            })
            .into_any_element()
    }

    fn drag_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.resizing {
            self.split = (f32::from(event.position.x) / f32::from(window.viewport_size().width))
                .clamp(0.2, 0.8);
            cx.notify();
        } else if self.comments.drag(event.position) {
            cx.notify();
        } else if self.body_dragging {
            if let Some((start, _)) = self.body_selection {
                let index = self
                    .body_layout
                    .index_for_position(event.position)
                    .unwrap_or_else(|nearest| nearest);
                self.body_selection = Some((start, index));
                cx.notify();
            }
        } else {
            self.paper_move(event, window, cx);
        }
    }

    fn end_drag(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.resizing = false;
        self.comments.dragging = false;
        self.body_dragging = false;
        self.paper.selecting = false;
        self.paper.pan_start = None;
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        profiling::scope!("Viewer::render");
        self.colors = Palette::current();
        if self.paper_focus.is_focused(window)
            || self.body_focus.is_focused(window)
            || self.comments.focused(window)
        {
            self.keyboard.reading = window.focused(cx);
        }
        let label = if self.paper.ready() {
            format!("{:.1}%", self.paper.magnification())
        } else {
            String::new()
        };
        if !self.zoom.read(cx).is_focused(window) && self.zoom.read(cx).value() != label {
            self.zoom.update(cx, |input, cx| input.set(label, cx));
        }
        let paper_popup = (self.menu == Some(Menu::Paper)).then(|| {
            let point = self.paper_menu_position;
            let x = point
                .x
                .min((window.viewport_size().width - px(232.)).max(px(0.)));
            let y = point
                .y
                .min((window.viewport_size().height - px(112.)).max(px(0.)));
            deferred(
                div().absolute().top(y).left(x).child(
                    anchored()
                        .snap_to_window()
                        .child(self.menu_contents(Menu::Paper, cx)),
                ),
            )
            .with_priority(1)
            .into_any_element()
        });
        let modal = self.dialog_overlay(cx);
        let has_document = self.view.count > 0;
        let width = f32::from(window.viewport_size().width);
        let compact = width * self.split < 245. || width * (1. - self.split) < 260.;
        let pane_layout = div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .child(
                div()
                    .w(relative(self.split))
                    .min_w(px(0.))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .when(!compact, |d| d.child(self.paper_header(cx)))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h(px(0.))
                            .child(self.paper_body(window.is_a11y_active(), cx))
                            .when(!self.view.comments.is_empty(), |d| {
                                d.child(self.comment_pane(CommentSide::Original, cx))
                            }),
                    ),
            )
            .child(
                div()
                    .id("splitter")
                    .role(Role::Slider)
                    .aria_label("原文側の幅（%）")
                    .aria_description("左右キーで調整、Enterで左右を均等にする")
                    .aria_orientation(Orientation::Horizontal)
                    .aria_numeric_value((self.split * 100.).round() as f64)
                    .aria_min_numeric_value(20.)
                    .aria_max_numeric_value(80.)
                    .aria_numeric_value_step(5.)
                    .track_focus(&self.keyboard.splitter)
                    .focus_ring(self.colors)
                    .on_a11y_action(AccessibleAction::SetValue, {
                        let viewer = cx.entity();
                        move |data, _, cx| {
                            if let Some(accesskit::ActionData::NumericValue(value)) = data
                                && value.is_finite()
                            {
                                viewer.update(cx, |v, cx| {
                                    v.split = (value.clamp(20., 80.) / 100.) as f32;
                                    cx.notify();
                                });
                            }
                        }
                    })
                    .w(px(5.))
                    .flex_shrink_0()
                    .flex()
                    .justify_center()
                    .cursor(CursorStyle::ResizeLeftRight)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _, _, _| v.resizing = true),
                    )
                    .child(div().w(px(1.)).h_full().bg(rgb(self.colors.border))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .when(!compact, |d| d.child(self.translation_header(cx)))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h(px(0.))
                            .child(self.translation_body(window.is_a11y_active(), cx))
                            .when(!self.view.comments.is_empty(), |d| {
                                d.child(self.comment_pane(CommentSide::Translated, cx))
                            }),
                    ),
            );
        div()
            .id("viewer")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(self.colors.background))
            .text_color(rgb(self.colors.ink))
            .font_family(UI_FONT)
            .text_size(px(14.))
            .line_height(px(20.))
            .on_key_down(cx.listener(Self::key))
            .on_key_up(cx.listener(|v, e: &KeyUpEvent, _, _| {
                if e.keystroke.key == "space" {
                    v.space = false;
                }
            }))
            .on_mouse_move(cx.listener(Self::drag_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::end_drag))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::end_drag))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::end_drag))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::end_drag))
            .on_drop(cx.listener(|v, paths: &ExternalPaths, window, cx| {
                if !v.file_dialog_open
                    && v.dialog.is_none()
                    && let Some(path) = paths.paths().iter().find(|path| {
                        path.extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
                    })
                {
                    v.open(path.clone(), window, cx);
                    cx.notify();
                }
            }))
            .when(self.menu.is_some(), |d| {
                d.child(deferred(
                    div()
                        .id("close-menu")
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|v, _, window, cx| v.close_menu(window, cx)),
                        )
                        .occlude(),
                ))
            })
            .child(
                div()
                    .id("reading-window")
                    .role(Role::Group)
                    .aria_label("PDF ビューアー")
                    .size_full()
                    .flex()
                    .flex_col()
                    .when(modal.is_some(), |d| {
                        d.a11y_synthetic_children(|tree| tree.parent_node().set_hidden())
                    })
                    .child(self.menu_bar(cx))
                    .child(
                        div()
                            .h(px(39.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .px(px(8.))
                            .child(self.button("open", "PDFを開く", Command::Open, true, cx)),
                    )
                    .when(self.search_visible && has_document, |d| {
                        d.child(self.search_bar(cx))
                    })
                    .when(compact, |d| {
                        d.child(self.paper_header(cx))
                            .child(self.translation_header(cx))
                    })
                    .child(pane_layout)
                    .child(self.footer()),
            )
            .children(paper_popup)
            .children(modal)
    }
}

#[cfg(windows)]
fn cpu_ticks() -> Option<(u64, u64)> {
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetSystemTimes};
    let (mut idle, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    Some((ticks(idle), ticks(kernel) + ticks(user)))
}

#[cfg(target_os = "macos")]
fn cpu_ticks() -> Option<(u64, u64)> {
    let mut ticks = [0u32; libc::HOST_CPU_LOAD_INFO_COUNT as usize];
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    let status = unsafe {
        let host = mach2::mach_init::mach_host_self();
        let result = libc::host_statistics(
            host,
            libc::HOST_CPU_LOAD_INFO,
            ticks.as_mut_ptr().cast(),
            &mut count,
        );
        mach2::mach_port::mach_port_deallocate(mach2::traps::mach_task_self(), host);
        result
    };
    (status == libc::KERN_SUCCESS && count == libc::HOST_CPU_LOAD_INFO_COUNT).then(|| {
        (
            u64::from(ticks[libc::CPU_STATE_IDLE as usize]),
            ticks.into_iter().map(u64::from).sum(),
        )
    })
}

fn cpu_percent(last: &mut Option<(u64, u64)>) -> Option<u64> {
    let (idle, all) = cpu_ticks()?;
    let (previous_idle, previous_all) = last.replace((idle, all))?;
    let elapsed = all.saturating_sub(previous_all);
    let running = elapsed.saturating_sub(idle.saturating_sub(previous_idle));
    (running * 100).checked_div(elapsed)
}

pub fn run(
    initial: Option<PathBuf>,
    #[cfg(all(windows, feature = "bench-support"))] bench: Option<benchmark::Config>,
) -> Result<(), String> {
    #[cfg(windows)]
    let platform = {
        profiling::scope!("Viewer::initialize Windows platform");
        gpui_windows::WindowsPlatform::new(false).map_err(|error| error.to_string())?
    };
    #[cfg(target_os = "macos")]
    let platform = gpui_macos::MacPlatform::new(false);
    let app = Application::with_platform(std::rc::Rc::new(platform));
    #[cfg(windows)]
    let app = app.with_assets(PickerAssets);
    #[cfg(target_os = "macos")]
    let finder_files = {
        let (send, receive) = async_channel::unbounded();
        app.on_open_urls(move |urls| {
            if let Some(path) = urls
                .into_iter()
                .filter_map(|s| url::Url::parse(&s).ok())
                .filter_map(|url| url.to_file_path().ok())
                .find(|path| {
                    path.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
                })
            {
                let _ = send.try_send(path);
            }
        });
        receive
    };
    app.run(move |cx| {
        profiling::scope!("Viewer::initialize window");
        crate::input::bind(cx);
        let model = pdf_reader::bundled_model();
        #[cfg(all(windows, feature = "bench-support"))]
        let model = bench
            .as_ref()
            .map_or(model, |bench| Ok(bench.model.clone()));
        let reader =
            model.and_then(|path| Reader::for_viewport(path).map_err(|error| error.to_string()));
        let title = if reader.is_ok() {
            TITLE.into()
        } else {
            format!("{TITLE} — 起動エラー").into()
        };
        let mut initial_size = size(px(1120.), px(780.));
        if let Some(display) = cx.primary_display() {
            let available = display.visible_bounds().size;
            initial_size.width = initial_size
                .width
                .min((available.width - px(24.)).max(px(650.)));
            initial_size.height = initial_size
                .height
                .min((available.height - px(56.)).max(px(420.)));
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                initial_size,
                cx,
            ))),
            window_min_size: Some(size(px(650.), px(420.))),
            titlebar: Some(TitlebarOptions {
                title: Some(title),
                ..Default::default()
            }),
            ..Default::default()
        };
        let window = match reader {
            Ok((reader, changes)) => {
                reader.set_use_ocr_worker(true);
                cx.open_window(options, move |window, cx| {
                    cx.new(move |cx| Viewer::new(reader, changes, initial, window, cx))
                })
                .map(|window| {
                    #[cfg(all(windows, feature = "bench-support"))]
                    if let Some(bench) = bench {
                        benchmark::start(bench, window, cx);
                    }
                    #[cfg(target_os = "macos")]
                    cx.spawn(async move |cx| {
                        while let Ok(path) = finder_files.recv().await {
                            if window
                                .update(cx, |viewer, window, cx| {
                                    if matches!(viewer.dialog.take(), Some(Dialog::Password)) {
                                        viewer.password.update(cx, |input, cx| input.set("", cx));
                                    }
                                    viewer.open(path, window, cx);
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    })
                    .detach();
                    #[cfg(all(windows, not(feature = "bench-support")))]
                    let _ = window;
                })
            }
            #[cfg(all(windows, feature = "bench-support"))]
            Err(error) if bench.is_some() => {
                bench.unwrap().finish(Err(error), cx);
                return;
            }
            Err(error) => cx
                .open_window(options, |_, cx| cx.new(|_| StartupError(error)))
                .map(|_| ()),
        };
        if let Err(error) = window {
            eprintln!("{error}");
            cx.quit();
            return;
        }
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
    Ok(())
}

struct StartupError(String);

impl Render for StartupError {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .p_6()
            .id("startup-error")
            .role(Role::Alert)
            .aria_label(format!("ビューアーを起動できませんでした。{}", self.0))
            .bg(rgb(Palette::current().background))
            .text_color(rgb(Palette::current().ink))
            .font_family(UI_FONT)
            .child("ビューアーを起動できませんでした。")
            .child(div().mt_2().child(self.0.clone()))
    }
}
