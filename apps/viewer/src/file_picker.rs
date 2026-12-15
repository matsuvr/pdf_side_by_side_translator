mod files;

use std::{
    borrow::Cow,
    ops::Range,
    path::{Path, PathBuf},
};

use gpui::{prelude::*, *};

use crate::{file_dialog::FileKind, input::TextInput};
use files::{Entry, Place, Target, read_target};

use crate::accessibility::{AccessibleControl, Palette, tab};
const ROW_HEIGHT: f32 = 29.;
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
    colors: Palette,
    close_focus: FocusHandle,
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
        let search =
            cx.new(|cx| TextInput::new("このフォルダーを検索", "このフォルダーを検索", false, cx));
        let file_name = cx.new(|cx| TextInput::new("ファイル名", "", false, cx));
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
            address: cx.new(|cx| TextInput::new("フォルダーのパス", "フォルダーのパス", false, cx)),
            search,
            file_name,
            colors: Palette::current(),
            close_focus: cx.focus_handle().tab_stop(true),
            list_focus: cx.focus_handle().tab_stop(true),
            open_focus: cx.focus_handle().tab_stop(true),
            cancel_focus: cx.focus_handle().tab_stop(true),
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
            "enter" | "return"
                if self.list_focus.is_focused(window)
                    || self.file_name.read(cx).is_focused(window) =>
            {
                self.open_selection(window, cx)
            }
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
        if reverse && self.close_focus.is_focused(window) {
            self.cancel_focus.focus(window, cx);
        } else if !reverse && self.cancel_focus.is_focused(window) {
            self.close_focus.focus(window, cx);
        } else {
            tab(window, cx, reverse);
        }
    }

    fn address_bar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.address.read(cx).is_focused(window) {
            return div()
                .flex_1()
                .min_w(px(0.))
                .child(self.address.clone())
                .into_any_element();
        }
        let colors = self.colors;
        let mut crumbs = div()
            .id("picker-breadcrumb")
            .role(Role::Button)
            .aria_label(format!(
                "フォルダーのパスを入力 {}",
                self.directory.display()
            ))
            .aria_keyshortcuts("Ctrl+L")
            .keyboard_button(colors, true)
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
            .border_color(rgb(colors.border))
            .bg(rgb(colors.surface))
            .cursor_text()
            .on_click(cx.listener(|picker, _, window, cx| picker.edit_address(window, cx)))
            .child(self.crumb(files::COMPUTER, PathBuf::new(), true, cx));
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
                .child(Self::icon("chevron-right", 12., colors.muted))
                .child(self.crumb(name, path.to_owned(), false, cx));
        }
        crumbs
            .child(div().flex_1())
            .child(Self::icon("rename", 14., colors.muted))
            .into_any_element()
    }

    fn crumb(
        &self,
        name: impl Into<SharedString>,
        path: PathBuf,
        pc: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let name = name.into();
        let colors = self.colors;
        let mut crumb = div()
            .id(SharedString::from(format!("crumb-{}", path.display())))
            .role(Role::Button)
            .aria_label(name.clone())
            .keyboard_button(colors, true)
            .h(px(25.))
            .px(px(5.))
            .flex()
            .items_center()
            .gap(px(4.))
            .max_w(relative(0.27))
            .rounded(px(3.))
            .cursor_pointer()
            .hover(move |style| style.bg(rgb(colors.hover)))
            .on_click(cx.listener(move |picker, _, window, cx| {
                cx.stop_propagation();
                picker.load(path.clone(), Navigation::Visit, false, window, cx);
            }));
        if pc {
            crumb = crumb.child(Self::icon("computer", 15., colors.accent));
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
        &self,
        name: &'static str,
        label: &'static str,
        enabled: bool,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        let colors = self.colors;
        div()
            .id(name)
            .keyboard_button(colors, enabled)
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
                    .hover(move |style| style.bg(rgb(colors.hover)))
                    .on_click(click)
            })
            .tooltip(move |_, cx| cx.new(|_| PickerTooltip(label)).into())
            .child(Self::icon(
                name,
                17.,
                if enabled { colors.ink } else { colors.muted },
            ))
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors;
        div()
            .id("picker-places")
            .w(relative(0.22))
            .min_w(px(118.))
            .max_w(px(174.))
            .flex_shrink_0()
            .overflow_y_scroll()
            .p(px(6.))
            .border_r_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.background))
            .children(self.places.iter().map(|place| {
                let path = place.path.clone();
                div()
                    .id(place.icon)
                    .role(Role::Button)
                    .aria_label(place.label)
                    .keyboard_button(colors, true)
                    .aria_description(if place.path == self.directory {
                        "現在のフォルダー"
                    } else {
                        ""
                    })
                    .h(px(31.))
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .rounded(px(4.))
                    .when(place.path == self.directory, |row| {
                        row.bg(rgb(colors.hover))
                            .underline()
                            .font_weight(FontWeight::BOLD)
                    })
                    .hover(move |row| row.bg(rgb(colors.hover)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |picker, _, window, cx| {
                        picker.load(path.clone(), Navigation::Visit, false, window, cx);
                    }))
                    .child(Self::icon(place.icon, 17., colors.accent))
                    .child(div().truncate().child(place.label))
            }))
    }

    fn table(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors;
        let header = div()
            .h(px(28.))
            .flex_shrink_0()
            .flex()
            .border_b_1()
            .border_color(rgb(colors.border))
            .text_color(rgb(colors.muted))
            .children(Column::ALL.into_iter().enumerate().map(|(index, column)| {
                Column::cell(column)
                    .id(("picker-column", index))
                    .role(Role::Button)
                    .aria_label(format!("{}で並べ替え", column.label()))
                    .keyboard_button(colors, true)
                    .aria_description(if self.sort != column {
                        "並べ替え"
                    } else if self.descending {
                        "降順"
                    } else {
                        "昇順"
                    })
                    .gap(px(4.))
                    .cursor_pointer()
                    .hover(move |cell| cell.bg(rgb(colors.hover)))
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
                .id("files-status")
                .live_status(label)
                .pt(px(22.))
                .px(px(8.))
                .text_color(rgb(colors.muted))
                .text_center()
                .child(label)
                .into_any_element()
        } else {
            uniform_list(
                "picker-files",
                self.visible.len(),
                cx.processor(|picker, range: Range<usize>, window, cx| {
                    range
                        .filter_map(|row| picker.visible.get(row).copied())
                        .map(|index| picker.row(index, window.scale_factor(), cx))
                        .collect()
                }),
            )
            .track_scroll(&self.list_scroll)
            .size_full()
            .into_any_element()
        };
        div()
            .id("picker-table")
            .role(Role::Group)
            .aria_label("ファイルとフォルダー")
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .child(header)
            .child(
                div()
                    .id("picker-list")
                    .role(Role::ListBox)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_clips_children())
                    .aria_label(format!("ファイルとフォルダー {} 件", self.visible.len()))
                    .track_focus(&self.list_focus)
                    .focus_ring(colors)
                    .flex_1()
                    .min_h(px(0.))
                    .child(body),
            )
    }

    fn row(&self, index: usize, scale: f32, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors = self.colors;
        let entry = &self.entries[index];
        let drive = self.directory.as_os_str().is_empty();
        let (icon, color, label) = if drive {
            ("drive", colors.accent, "ドライブ")
        } else if entry.folder {
            ("folder", colors.accent, "フォルダー")
        } else {
            ("file", colors.accent, self.kind.label())
        };
        div()
            .id(index)
            .role(Role::ListBoxOption)
            .aria_description(format!(
                "{label} {} {}",
                entry.modified_label(),
                entry.size_label()
            ))
            .aria_label(entry.name.clone())
            .aria_selected(self.selected == Some(index))
            .a11y_synthetic_children({
                let viewport = self.list_scroll.0.borrow().base_handle.clone();
                move |tree| {
                    let bounds = viewport.bounds();
                    let physical = |v: Pixels| f64::from(f32::from(v) * scale);
                    let clip = accesskit::Rect {
                        x0: physical(bounds.left()),
                        y0: physical(bounds.top()),
                        x1: physical(bounds.right()),
                        y1: physical(bounds.bottom()),
                    };
                    let node = tree.parent_node();
                    if let Some(rect) = node.bounds() {
                        let visible = rect.intersect(clip);
                        if visible.is_empty() {
                            node.set_hidden();
                        } else {
                            node.set_bounds(visible);
                        }
                    }
                }
            })
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .when(self.selected == Some(index), |row| {
                row.aria_active_descendant()
                    .bg(rgb(colors.hover))
                    .border_l_2()
                    .border_color(rgb(colors.accent))
                    .font_weight(FontWeight::BOLD)
            })
            .hover(move |row| row.bg(rgb(colors.hover)))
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
                    .text_color(rgb(colors.muted))
                    .child(div().truncate().child(entry.modified_label())),
            )
            .child(
                Column::Kind
                    .cell()
                    .text_color(rgb(colors.muted))
                    .child(div().truncate().child(label)),
            )
            .child(
                Column::Size
                    .cell()
                    .text_color(rgb(colors.muted))
                    .child(div().truncate().child(entry.size_label())),
            )
    }
}

struct PickerTooltip(&'static str);

impl Render for PickerTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::current();
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(4.))
            .bg(rgb(colors.accent))
            .text_color(rgb(colors.on_accent))
            .text_size(px(12.))
            .child(self.0)
    }
}

impl Render for FilePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.colors = Palette::current();
        let colors = self.colors;
        let can_open = self.open_enabled(cx);
        let open = div()
            .id("picker-open")
            .role(Role::Button)
            .aria_label("開く")
            .flex_shrink_0()
            .h(px(31.))
            .px(px(16.))
            .flex()
            .items_center()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(colors.border))
            .when(can_open, |d| d.track_focus(&self.open_focus))
            .keyboard_button(colors, can_open)
            .when_else(
                can_open,
                |d| {
                    d.bg(rgb(colors.surface))
                        .text_color(rgb(colors.accent))
                        .font_weight(FontWeight::BOLD)
                        .cursor_pointer()
                        .hover(|d| d.underline())
                        .on_click(
                            cx.listener(|picker, _, window, cx| picker.open_selection(window, cx)),
                        )
                },
                |d| d.bg(rgb(colors.background)).text_color(rgb(colors.muted)),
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
            .border_color(rgb(colors.border))
            .focus_ring(colors)
            .bg(rgb(colors.surface))
            .cursor_pointer()
            .hover(move |d| d.bg(rgb(colors.hover)))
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
                    .child(Self::icon("file", 18., colors.accent))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.kind.title()),
                    ),
            )
            .child(
                self.icon_button(
                    "close",
                    "閉じる",
                    true,
                    cx.listener(|_, _, _, cx| cx.emit(PickerEvent::Cancel)),
                )
                .track_focus(&self.close_focus),
            );
        let navigation = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(12.))
            .pb(px(9.))
            .child(self.icon_button(
                "back",
                "戻る",
                !self.back.is_empty(),
                cx.listener(|picker, _, window, cx| picker.go(Navigation::Back, window, cx)),
            ))
            .child(self.icon_button(
                "forward",
                "進む",
                !self.forward.is_empty(),
                cx.listener(|picker, _, window, cx| picker.go(Navigation::Forward, window, cx)),
            ))
            .child(self.icon_button(
                "up",
                "上のフォルダー",
                !self.directory.as_os_str().is_empty(),
                cx.listener(|picker, _, window, cx| picker.go_up(window, cx)),
            ))
            .child(self.address_bar(window, cx))
            .child(self.icon_button(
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
                    .child(Self::icon("search", 16., colors.muted))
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
                    .id("picker-error")
                    .role(Role::Alert)
                    .aria_label(error.clone())
                    .text_color(rgb(colors.error))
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
                            .border_color(rgb(colors.border))
                            .bg(rgb(colors.surface))
                            .text_color(rgb(colors.muted))
                            .child(self.kind.label()),
                    )
                    .child(open)
                    .child(cancel),
            );
        div()
            .id("picker-dialog")
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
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
            .border_color(rgb(colors.border))
            .shadow_lg()
            .bg(rgb(colors.background))
            .text_color(rgb(colors.ink))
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
                    .border_color(rgb(colors.border))
                    .bg(rgb(colors.surface))
                    .child(self.sidebar(cx))
                    .child(self.table(cx)),
            )
            .child(footer)
    }
}
