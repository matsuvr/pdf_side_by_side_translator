mod files;

use std::{
    borrow::Cow,
    ops::Range,
    path::{Path, PathBuf},
};

use gpui::{prelude::*, *};

use crate::input::TextInput;
use files::{Entry, Place, Target, read_target};

const INK: u32 = 0x1a1a1a;
const MUTED: u32 = 0x575d66;
const BORDER: u32 = 0xdce0e5;
const SURFACE: u32 = 0xf5f7fa;
const HOVER: u32 = 0xecf3fb;
const SELECTED: u32 = 0xdcecff;
const ACCENT: u32 = 0x005fb8;
const ROW_HEIGHT: f32 = 29.;
#[derive(Clone, Copy)]
pub(crate) enum FileKind {
    #[cfg(target_os = "macos")]
    Pdf,
    Model,
}

impl FileKind {
    fn title(self) -> &'static str {
        match self {
            #[cfg(target_os = "macos")]
            Self::Pdf => "PDFを開く",
            Self::Model => "モデルを選択",
        }
    }

    fn label(self) -> &'static str {
        match self {
            #[cfg(target_os = "macos")]
            Self::Pdf => "PDF (*.pdf)",
            Self::Model => "GGUF モデル (*.gguf)",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            #[cfg(target_os = "macos")]
            Self::Pdf => "pdf",
            Self::Model => "gguf",
        }
    }
}

pub(crate) struct PickerAssets;

impl AssetSource for PickerAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        macro_rules! icons {
            ($($name:literal),* $(,)?) => {
                match path {
                    $($name => Some(Cow::Borrowed(
                        include_bytes!(concat!("../assets/file-picker/", $name, ".svg")).as_slice()
                    )),)*
                    _ => None,
                }
            };
        }
        Ok(icons!(
            "back",
            "forward",
            "up",
            "refresh",
            "chevron-right",
            "close",
            "search",
            "home",
            "desktop",
            "downloads",
            "documents",
            "pictures",
            "computer",
            "drive",
            "folder",
            "file",
            "rename",
        ))
    }

    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

pub(crate) enum PickerEvent {
    Open(PathBuf),
    Cancel,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Navigation {
    Initial,
    Visit,
    Back,
    Forward,
    Refresh,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    Name,
    Modified,
    Kind,
    Size,
}

impl Column {
    const ALL: [Self; 4] = [Self::Name, Self::Modified, Self::Kind, Self::Size];

    fn label(self) -> &'static str {
        match self {
            Self::Name => "名前",
            Self::Modified => "更新日時",
            Self::Kind => "種類",
            Self::Size => "サイズ",
        }
    }

    fn cell(self) -> Div {
        let cell = div()
            .h_full()
            .px(px(9.))
            .flex()
            .items_center()
            .overflow_hidden();
        match self {
            Self::Name => cell.flex_1().min_w(px(0.)).gap(px(7.)),
            Self::Modified => cell.w(relative(0.26)).max_w(px(142.)).flex_shrink_0(),
            Self::Kind => cell.w(relative(0.19)).max_w(px(108.)).flex_shrink_0(),
            Self::Size => cell
                .w(relative(0.15))
                .max_w(px(90.))
                .flex_shrink_0()
                .justify_end(),
        }
    }
}

pub(crate) struct FilePicker {
    kind: FileKind,
    places: Vec<Place>,
    directory: PathBuf,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    entries: Vec<Entry>,
    visible: Vec<usize>,
    selected: Option<usize>,
    sort: Column,
    descending: bool,
    query: String,
    error: Option<String>,
    load: Option<Task<()>>,
    address: Entity<TextInput>,
    search: Entity<TextInput>,
    file_name: Entity<TextInput>,
    list_focus: FocusHandle,
    open_focus: FocusHandle,
    cancel_focus: FocusHandle,
    list_scroll: UniformListScrollHandle,
}

impl EventEmitter<PickerEvent> for FilePicker {}

impl FilePicker {
    pub(crate) fn new(kind: FileKind, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let places = files::places();
        let start = places
            .iter()
            .find(|place| place.icon == "home")
            .map(|place| place.path.clone())
            .unwrap_or_default();
        let search = cx.new(|cx| TextInput::new("このフォルダーを検索", false, cx));
        let file_name = cx.new(|cx| TextInput::new("", false, cx));
        cx.observe(&search, |picker, input, cx| {
            let query = input.read(cx).value().trim().to_lowercase();
            if picker.query != query {
                picker.query = query;
                picker.update_visible(cx);
                picker
                    .list_scroll
                    .scroll_to_item_strict(0, ScrollStrategy::Top);
                cx.notify();
            }
        })
        .detach();
        cx.observe(&file_name, |_, _, cx| cx.notify()).detach();
        file_name.focus_handle(cx).focus(window, cx);
        let mut picker = Self {
            kind,
            places,
            directory: PathBuf::new(),
            back: Vec::new(),
            forward: Vec::new(),
            entries: Vec::new(),
            visible: Vec::new(),
            selected: None,
            sort: Column::Name,
            descending: false,
            query: String::new(),
            error: None,
            load: None,
            address: cx.new(|cx| TextInput::new("フォルダーのパス", false, cx)),
            search,
            file_name,
            list_focus: cx.focus_handle(),
            open_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            list_scroll: UniformListScrollHandle::new(),
        };
        picker.load(start, Navigation::Initial, false, window, cx);
        picker
    }

    fn load(
        &mut self,
        path: PathBuf,
        navigation: Navigation,
        allow_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if navigation == Navigation::Visit
            && path == self.directory
            && !allow_file
            && self.load.is_none()
        {
            return;
        }
        self.error = None;
        let focus_list =
            navigation != Navigation::Refresh && self.address.read(cx).is_focused(window);
        let kind = self.kind;
        let read = cx.background_spawn(async move {
            let path = if path.as_os_str().is_empty() {
                path
            } else {
                std::path::absolute(&path).unwrap_or(path)
            };
            let result = read_target(&path, allow_file, kind);
            if navigation == Navigation::Initial && result.is_err() && !path.as_os_str().is_empty()
            {
                return (PathBuf::new(), read_target(Path::new(""), false, kind));
            }
            (path, result)
        });
        self.load = Some(cx.spawn_in(window, async move |this, cx| {
            let (path, result) = read.await;
            this.update_in(cx, |picker, window, cx| {
                picker.load = None;
                match result {
                    Ok(Target::Folder(entries)) => {
                        picker.set_folder(path, navigation, entries, cx);
                        if focus_list && picker.address.read(cx).is_focused(window) {
                            picker.list_focus.focus(window, cx);
                        }
                    }
                    Ok(Target::File) => cx.emit(PickerEvent::Open(path)),
                    Err(error) => picker.error = Some(error.to_string()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn set_folder(
        &mut self,
        path: PathBuf,
        navigation: Navigation,
        entries: Vec<Entry>,
        cx: &mut Context<Self>,
    ) {
        use std::mem::replace;
        let previous = replace(&mut self.directory, path);
        match navigation {
            Navigation::Visit if previous != self.directory => {
                self.back.push(previous);
                self.forward.clear();
            }
            Navigation::Back => {
                self.back.pop();
                self.forward.push(previous);
            }
            Navigation::Forward => {
                self.forward.pop();
                self.back.push(previous);
            }
            _ => {}
        }
        if !matches!(navigation, Navigation::Initial | Navigation::Refresh) {
            self.query.clear();
            self.search.update(cx, |input, cx| input.set("", cx));
        }
        if navigation != Navigation::Initial {
            self.set_selection(None, cx);
        }
        self.entries = entries;
        self.update_visible(cx);
        self.list_scroll
            .scroll_to_item_strict(0, ScrollStrategy::Top);
    }

    fn go(&mut self, navigation: Navigation, window: &mut Window, cx: &mut Context<Self>) {
        let path = match navigation {
            Navigation::Back => self.back.last().cloned(),
            Navigation::Forward => self.forward.last().cloned(),
            Navigation::Refresh => Some(self.directory.clone()),
            _ => None,
        };
        if let Some(path) = path {
            self.load(path, navigation, false, window, cx);
        }
    }

    fn go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.directory.as_os_str().is_empty() {
            let parent = self.directory.parent().unwrap_or(Path::new("")).to_owned();
            self.load(parent, Navigation::Visit, false, window, cx);
        }
    }

    fn edit_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.address.read(cx).is_focused(window) {
            let path = self.directory.to_string_lossy().into_owned();
            self.address.update(cx, |input, cx| input.set(path, cx));
        }
        self.address.focus_handle(cx).focus(window, cx);
        self.address.update(cx, TextInput::select_contents);
        cx.notify();
    }

    fn update_visible(&mut self, cx: &mut Context<Self>) {
        self.visible = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.search_name.contains(&self.query))
            .map(|(index, _)| index)
            .collect();
        self.visible.sort_unstable_by(|&left, &right| {
            let a = &self.entries[left];
            let b = &self.entries[right];
            let folders_first = b.folder.cmp(&a.folder);
            if self.sort == Column::Kind {
                let groups = if self.descending {
                    folders_first.reverse()
                } else {
                    folders_first
                };
                return groups.then_with(|| a.compare_name(b));
            }
            let by_column = match self.sort {
                Column::Modified => a.modified.cmp(&b.modified),
                Column::Size => a.size.cmp(&b.size),
                Column::Name | Column::Kind => std::cmp::Ordering::Equal,
            };
            let order = by_column.then_with(|| a.compare_name(b));
            folders_first.then(if self.descending {
                order.reverse()
            } else {
                order
            })
        });
        if let Some(index) = self.selected
            && !self.visible.contains(&index)
        {
            if self.file_name.read(cx).value() == self.entries[index].name {
                self.set_selection(None, cx);
            } else {
                self.selected = None;
            }
        }
    }

    fn set_selection(&mut self, selection: Option<usize>, cx: &mut Context<Self>) {
        self.selected = selection;
        let name = selection.map_or_else(String::new, |index| self.entries[index].name.clone());
        self.file_name.update(cx, |input, cx| input.set(name, cx));
        self.error = None;
        cx.notify();
    }

    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(&index) = self.visible.get(row) {
            self.set_selection(Some(index), cx);
            self.list_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    fn open_enabled(&self, cx: &App) -> bool {
        self.load.is_none() && !self.file_name.read(cx).value().trim().is_empty()
    }

    fn open_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_enabled(cx) {
            let name = self.file_name.read(cx).value();
            let path = self
                .selected
                .and_then(|index| self.entries.get(index))
                .filter(|entry| entry.name == name)
                .map_or_else(
                    || self.directory.join(name.trim().trim_matches('"')),
                    |entry| entry.path.clone(),
                );
            self.load(path, Navigation::Visit, true, window, cx);
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        match key {
            "escape" if self.address.read(cx).is_focused(window) => {
                self.list_focus.focus(window, cx);
            }
            "escape" => cx.emit(PickerEvent::Cancel),
            "enter" | "return" if self.cancel_focus.is_focused(window) => {
                cx.emit(PickerEvent::Cancel)
            }
            "enter" | "return" if self.address.read(cx).is_focused(window) => {
                let text = self.address.read(cx).value().trim().trim_matches('"');
                let path = if text.is_empty() {
                    PathBuf::new()
                } else {
                    self.directory.join(text)
                };
                self.load(path, Navigation::Visit, !text.is_empty(), window, cx);
            }
            "enter" | "return" if self.search.read(cx).is_focused(window) => {
                self.list_focus.focus(window, cx);
                self.select_row(0, cx);
            }
            "enter" | "return" => self.open_selection(window, cx),
            "space" if self.open_focus.is_focused(window) => self.open_selection(window, cx),
            "space" if self.cancel_focus.is_focused(window) => cx.emit(PickerEvent::Cancel),
            "l" if mods.secondary(cx) => self.edit_address(window, cx),
            "e" | "f" if mods.secondary(cx) => self.search.focus_handle(cx).focus(window, cx),
            "left" if mods.alt => self.go(Navigation::Back, window, cx),
            "right" if mods.alt => self.go(Navigation::Forward, window, cx),
            "up" if mods.alt => self.go_up(window, cx),
            "f5" => self.go(Navigation::Refresh, window, cx),
            "tab" => self.tab(mods.shift, window, cx),
            "up" | "down" | "home" | "end" | "pageup" | "pagedown"
                if self.list_focus.is_focused(window) =>
            {
                let last = self.visible.len().saturating_sub(1);
                let row = self
                    .selected
                    .and_then(|index| self.visible.iter().position(|&item| item == index));
                let next = match key {
                    "up" => row.map_or(last, |row| row.saturating_sub(1)),
                    "down" => row.map_or(0, |row| row + 1),
                    "pageup" => row.unwrap_or(0).saturating_sub(8),
                    "pagedown" => row.map_or(0, |row| row + 8),
                    "end" => last,
                    _ => 0,
                };
                self.select_row(next.min(last), cx);
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn tab(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        let order = [
            self.address.focus_handle(cx),
            self.search.focus_handle(cx),
            self.list_focus.clone(),
            self.file_name.focus_handle(cx),
            self.open_focus.clone(),
            self.cancel_focus.clone(),
        ];
        let current = order
            .iter()
            .position(|focus| focus.is_focused(window))
            .unwrap_or(0);
        let step = if reverse { order.len() - 1 } else { 1 };
        let mut next = (current + step) % order.len();
        if next == 4 && !self.open_enabled(cx) {
            next = (next + step) % order.len();
        }
        if next == 0 {
            self.edit_address(window, cx);
        } else {
            order[next].focus(window, cx);
        }
    }

    // Adapted from GPUIFileManager's render_address_bar (MIT, Paolo Falomo).
    // https://github.com/XPOL555/GPUIFileManager/blob/52df4eeff90594db5f62dc2b789b493f8889e909/src/app/address_bar.rs
    fn address_bar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.address.read(cx).is_focused(window) {
            return div()
                .flex_1()
                .min_w(px(0.))
                .child(self.address.clone())
                .into_any_element();
        }
        let mut crumbs = div()
            .id("picker-breadcrumb")
            .flex_1()
            .min_w(px(0.))
            .h(px(31.))
            .flex()
            .items_center()
            .px(px(3.))
            .gap(px(2.))
            .overflow_hidden()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(BORDER))
            .bg(white())
            .cursor_text()
            .on_click(cx.listener(|picker, _, window, cx| picker.edit_address(window, cx)))
            .child(Self::crumb(files::COMPUTER, PathBuf::new(), true, cx));
        let ancestors: Vec<_> = self
            .directory
            .ancestors()
            .filter(|path| !path.as_os_str().is_empty())
            .take(3)
            .collect();
        for path in ancestors.into_iter().rev() {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().trim_end_matches('\\').to_owned());
            crumbs = crumbs
                .child(Self::icon("chevron-right", 12., MUTED))
                .child(Self::crumb(name, path.to_owned(), false, cx));
        }
        crumbs
            .child(div().flex_1())
            .child(Self::icon("rename", 14., MUTED))
            .into_any_element()
    }

    fn crumb(
        name: impl Into<SharedString>,
        path: PathBuf,
        pc: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let name = name.into();
        let mut crumb = div()
            .id(SharedString::from(format!("crumb-{}", path.display())))
            .h(px(25.))
            .px(px(5.))
            .flex()
            .items_center()
            .gap(px(4.))
            .max_w(relative(0.27))
            .rounded(px(3.))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(HOVER)))
            .on_click(cx.listener(move |picker, _, window, cx| {
                cx.stop_propagation();
                picker.load(path.clone(), Navigation::Visit, false, window, cx);
            }));
        if pc {
            crumb = crumb.child(Self::icon("computer", 15., ACCENT));
        }
        crumb.child(div().truncate().child(name))
    }

    fn icon(name: &'static str, size: f32, color: u32) -> Svg {
        svg()
            .path(name)
            .size(px(size))
            .flex_shrink_0()
            .text_color(rgb(color))
    }

    fn icon_button(
        name: &'static str,
        label: &'static str,
        enabled: bool,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        div()
            .id(name)
            .role(Role::Button)
            .aria_label(label)
            .w(px(29.))
            .h(px(29.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .when(enabled, |button| {
                button
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(HOVER)))
                    .on_click(click)
            })
            .tooltip(move |_, cx| cx.new(|_| PickerTooltip(label)).into())
            .child(Self::icon(name, 17., if enabled { INK } else { 0x9aa1aa }))
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("picker-places")
            .w(relative(0.22))
            .min_w(px(118.))
            .max_w(px(174.))
            .flex_shrink_0()
            .overflow_y_scroll()
            .p(px(6.))
            .border_r_1()
            .border_color(rgb(BORDER))
            .bg(rgb(SURFACE))
            .children(self.places.iter().map(|place| {
                let path = place.path.clone();
                div()
                    .id(place.icon)
                    .role(Role::Button)
                    .aria_label(place.label)
                    .h(px(31.))
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .rounded(px(4.))
                    .when(place.path == self.directory, |row| row.bg(rgb(SELECTED)))
                    .hover(|row| row.bg(rgb(HOVER)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |picker, _, window, cx| {
                        picker.load(path.clone(), Navigation::Visit, false, window, cx);
                    }))
                    .child(Self::icon(place.icon, 17., ACCENT))
                    .child(div().truncate().child(place.label))
            }))
    }

    fn table(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let header = div()
            .h(px(28.))
            .flex_shrink_0()
            .flex()
            .border_b_1()
            .border_color(rgb(BORDER))
            .text_color(rgb(MUTED))
            .children(Column::ALL.into_iter().enumerate().map(|(index, column)| {
                Column::cell(column)
                    .id(("picker-column", index))
                    .role(Role::ColumnHeader)
                    .aria_label(column.label())
                    .gap(px(4.))
                    .cursor_pointer()
                    .hover(|cell| cell.bg(rgb(HOVER)))
                    .on_click(cx.listener(move |picker, _, _, cx| {
                        picker.descending = picker.sort == column && !picker.descending;
                        picker.sort = column;
                        picker.update_visible(cx);
                        picker
                            .list_scroll
                            .scroll_to_item_strict(0, ScrollStrategy::Top);
                        cx.notify();
                    }))
                    .child(div().truncate().child(column.label()))
                    .when(self.sort == column, |cell| {
                        cell.child(if self.descending { "▾" } else { "▴" })
                    })
            }));
        let body = if self.load.is_some() || self.visible.is_empty() {
            let label = if self.load.is_some() {
                "読み込み中…"
            } else if self.query.is_empty() {
                "表示できるファイルやフォルダーはありません。"
            } else {
                "検索条件に一致する項目はありません。"
            };
            div()
                .pt(px(22.))
                .px(px(8.))
                .text_color(rgb(MUTED))
                .text_center()
                .child(label)
                .into_any_element()
        } else {
            uniform_list(
                "picker-files",
                self.visible.len(),
                cx.processor(|picker, range: Range<usize>, _, cx| {
                    range
                        .filter_map(|row| picker.visible.get(row).copied())
                        .map(|index| picker.row(index, cx))
                        .collect()
                }),
            )
            .track_scroll(&self.list_scroll)
            .size_full()
            .into_any_element()
        };
        div()
            .id("picker-table")
            .role(Role::List)
            .aria_label("ファイルとフォルダー")
            .track_focus(&self.list_focus)
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h(px(0.)).child(body))
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let entry = &self.entries[index];
        let drive = self.directory.as_os_str().is_empty();
        let (icon, color, label) = if drive {
            ("drive", ACCENT, "ドライブ")
        } else if entry.folder {
            ("folder", 0xb47812, "フォルダー")
        } else {
            ("file", ACCENT, self.kind.label())
        };
        div()
            .id(index)
            .role(Role::ListItem)
            .aria_label(entry.name.clone())
            .aria_selected(self.selected == Some(index))
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .when(self.selected == Some(index), |row| row.bg(rgb(SELECTED)))
            .hover(|row| row.bg(rgb(HOVER)))
            .cursor_pointer()
            .on_click(cx.listener(move |picker, event: &ClickEvent, window, cx| {
                picker.list_focus.focus(window, cx);
                picker.set_selection(Some(index), cx);
                if event.click_count() == 2 {
                    picker.open_selection(window, cx);
                }
            }))
            .child(
                Column::Name
                    .cell()
                    .child(Self::icon(icon, 17., color))
                    .child(div().truncate().child(entry.name.clone())),
            )
            .child(
                Column::Modified
                    .cell()
                    .text_color(rgb(MUTED))
                    .child(div().truncate().child(entry.modified_label())),
            )
            .child(
                Column::Kind
                    .cell()
                    .text_color(rgb(MUTED))
                    .child(div().truncate().child(label)),
            )
            .child(
                Column::Size
                    .cell()
                    .text_color(rgb(MUTED))
                    .child(div().truncate().child(entry.size_label())),
            )
    }
}

struct PickerTooltip(&'static str);

impl Render for PickerTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(4.))
            .bg(rgb(INK))
            .text_color(white())
            .text_size(px(12.))
            .child(self.0)
    }
}

impl Render for FilePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let can_open = self.open_enabled(cx);
        let open = div()
            .id("picker-open")
            .role(Role::Button)
            .aria_label("開く")
            .track_focus(&self.open_focus)
            .flex_shrink_0()
            .h(px(31.))
            .px(px(16.))
            .flex()
            .items_center()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(if self.open_focus.is_focused(window) {
                INK
            } else {
                BORDER
            }))
            .when_else(
                can_open,
                |d| {
                    d.bg(rgb(ACCENT))
                        .text_color(white())
                        .cursor_pointer()
                        .hover(|d| d.bg(rgb(0x0e6bc4)))
                        .on_click(
                            cx.listener(|picker, _, window, cx| picker.open_selection(window, cx)),
                        )
                },
                |d| d.bg(rgb(0xe9ecf1)).text_color(rgb(MUTED)),
            )
            .child("開く");
        let cancel = div()
            .id("picker-cancel")
            .role(Role::Button)
            .aria_label("キャンセル")
            .track_focus(&self.cancel_focus)
            .flex_shrink_0()
            .h(px(31.))
            .px(px(12.))
            .flex()
            .items_center()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(if self.cancel_focus.is_focused(window) {
                ACCENT
            } else {
                BORDER
            }))
            .bg(white())
            .cursor_pointer()
            .hover(|d| d.bg(rgb(HOVER)))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(PickerEvent::Cancel)))
            .child("キャンセル");
        let title = div()
            .h(px(38.))
            .flex_shrink_0()
            .px(px(12.))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(Self::icon("file", 18., ACCENT))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.kind.title()),
                    ),
            )
            .child(Self::icon_button(
                "close",
                "閉じる",
                true,
                cx.listener(|_, _, _, cx| cx.emit(PickerEvent::Cancel)),
            ));
        let navigation = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(12.))
            .pb(px(9.))
            .child(Self::icon_button(
                "back",
                "戻る",
                !self.back.is_empty(),
                cx.listener(|picker, _, window, cx| picker.go(Navigation::Back, window, cx)),
            ))
            .child(Self::icon_button(
                "forward",
                "進む",
                !self.forward.is_empty(),
                cx.listener(|picker, _, window, cx| picker.go(Navigation::Forward, window, cx)),
            ))
            .child(Self::icon_button(
                "up",
                "上のフォルダー",
                !self.directory.as_os_str().is_empty(),
                cx.listener(|picker, _, window, cx| picker.go_up(window, cx)),
            ))
            .child(self.address_bar(window, cx))
            .child(Self::icon_button(
                "refresh",
                "最新の情報に更新",
                true,
                cx.listener(|picker, _, window, cx| picker.go(Navigation::Refresh, window, cx)),
            ))
            .child(
                div()
                    .w(relative(0.25))
                    .max_w(px(218.))
                    .min_w(px(140.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(Self::icon("search", 16., MUTED))
                    .child(self.search.clone()),
            );
        let footer = div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .children(self.error.as_ref().map(|error| {
                div()
                    .px(px(4.))
                    .text_color(rgb(0xa12622))
                    .truncate()
                    .child(error.clone())
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_shrink_0().child("ファイル名"))
                    .child(div().flex_1().min_w(px(0.)).child(self.file_name.clone()))
                    .child(
                        div()
                            .h(px(31.))
                            .px(px(8.))
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(rgb(BORDER))
                            .bg(white())
                            .text_color(rgb(MUTED))
                            .child(self.kind.label()),
                    )
                    .child(open)
                    .child(cancel),
            );
        div()
            .id("picker-dialog")
            .role(Role::Dialog)
            .aria_label(self.kind.title())
            .w(px(960.))
            .max_w(relative(0.95))
            .h(px(590.))
            .max_h(relative(0.94))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(0xc7cdd6))
            .shadow_lg()
            .bg(rgb(SURFACE))
            .text_color(rgb(INK))
            .text_size(px(13.))
            .on_key_down(cx.listener(Self::key))
            .child(title)
            .child(navigation)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .border_y_1()
                    .border_color(rgb(BORDER))
                    .bg(white())
                    .child(self.sidebar(cx))
                    .child(self.table(cx)),
            )
            .child(footer)
    }
}
