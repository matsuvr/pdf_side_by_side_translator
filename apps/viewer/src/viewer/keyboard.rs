use super::*;
use unicode_segmentation::UnicodeSegmentation;

pub(super) const MENUS: [(Menu, &str); 6] = [
    (Menu::File, "ファイル"),
    (Menu::Selection, "選択・コピー"),
    (Menu::View, "表示"),
    (Menu::Translation, "翻訳"),
    (Menu::Model, "モデル設定"),
    (Menu::Help, "ヘルプ"),
];

impl Menu {
    pub(super) fn bar_index(self) -> Option<usize> {
        MENUS.iter().position(|(menu, _)| *menu == self)
    }

    pub(super) fn focus(self, keyboard: &Keyboard) -> &FocusHandle {
        match self {
            Self::Zoom => &keyboard.zoom,
            Self::Ocr => &keyboard.ocr,
            Self::Recent => &keyboard.bar[0],
            _ => &keyboard.bar[self.bar_index().unwrap_or(0)],
        }
    }
}

pub(super) struct Keyboard {
    pub open: FocusHandle,
    bar: [FocusHandle; MENUS.len()],
    zoom: FocusHandle,
    ocr: FocusHandle,
    pub popup: FocusHandle,
    pub item: usize,
    pub scroll: ScrollHandle,
    pub splitter: FocusHandle,
    pub info: FocusHandle,
    pub info_scroll: ScrollHandle,
    pub close: FocusHandle,
    pub reading: Option<FocusHandle>,
    pub restore: Option<FocusHandle>,
}

impl Keyboard {
    pub fn new(cx: &mut App) -> Self {
        let stop = || cx.focus_handle().tab_stop(true);
        Self {
            open: stop(),
            bar: std::array::from_fn(|_| stop()),
            zoom: stop(),
            ocr: stop(),
            splitter: stop(),
            info: stop(),
            close: stop(),
            popup: cx.focus_handle(),
            item: 0,
            scroll: ScrollHandle::new(),
            info_scroll: ScrollHandle::new(),
            reading: None,
            restore: None,
        }
    }
}

fn step(index: usize, count: usize, reverse: bool) -> usize {
    (index + if reverse { count - 1 } else { 1 }) % count
}

fn scroll(handle: &ScrollHandle, key: &str) -> bool {
    let y = handle.offset().y;
    let page = (handle.bounds().size.height - px(20.)).max(px(20.));
    let y = match key {
        "up" => y + px(40.),
        "down" => y - px(40.),
        "pageup" => y + page,
        "pagedown" => y - page,
        "home" => px(0.),
        "end" => -handle.max_offset().y,
        _ => return false,
    };
    handle.set_offset(point(px(0.), y.clamp(-handle.max_offset().y, px(0.))));
    true
}

fn extend(text: &str, range: Option<(usize, usize)>, key: &str) -> (usize, usize) {
    let (anchor, end) = range.unwrap_or_default();
    let end = text.floor_char_boundary(end.min(text.len()));
    let target = match key {
        "home" => 0,
        "end" => text.len(),
        "left" => text[..end]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i),
        _ => end + text[end..].graphemes(true).next().map_or(0, str::len),
    };
    (text.floor_char_boundary(anchor.min(text.len())), target)
}

impl Viewer {
    pub(super) fn show_menu(
        &mut self,
        menu: Menu,
        last: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.menu_rows(menu);
        let enabled = |row: &(_, _, _, bool)| row.3;
        self.keyboard.item = if last {
            rows.iter().rposition(enabled)
        } else {
            rows.iter().position(enabled)
        }
        .unwrap_or(0);
        self.keyboard.scroll = ScrollHandle::new();
        self.keyboard.scroll.scroll_to_item(self.keyboard.item);
        self.menu = Some(menu);
        self.keyboard.popup.focus(window, cx);
        cx.notify();
    }

    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.take() {
            if menu == Menu::Paper {
                self.paper_focus.focus(window, cx);
            } else {
                menu.focus(&self.keyboard).focus(window, cx);
            }
            cx.notify();
        }
    }

    fn menu_key(
        &mut self,
        menu: Menu,
        key: &str,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.menu_rows(menu);
        let index = self.keyboard.item;
        let item = rows.get(index).filter(|row| row.3);
        match key {
            "escape" | "left" if menu == Menu::Recent => {
                self.show_menu(Menu::File, false, window, cx)
            }
            "escape" => self.close_menu(window, cx),
            "tab" => {
                self.close_menu(window, cx);
                tab(window, cx, reverse);
            }
            "right" if matches!(item.map(|row| &row.2), Some(Command::ShowRecent)) => {
                self.show_menu(Menu::Recent, false, window, cx);
            }
            "left" | "right" => {
                if let Some(i) = menu.bar_index() {
                    self.show_menu(
                        MENUS[step(i, MENUS.len(), key == "left")].0,
                        false,
                        window,
                        cx,
                    );
                }
            }
            "up" | "down" | "home" | "end" => {
                let mut i = match key {
                    "home" => rows.len().saturating_sub(1),
                    "end" => 0,
                    _ => index,
                };
                for _ in 0..rows.len() {
                    i = step(i, rows.len(), matches!(key, "up" | "end"));
                    if rows[i].3 {
                        self.keyboard.item = i;
                        self.keyboard.scroll.scroll_to_item(i);
                        cx.notify();
                        break;
                    }
                }
            }
            "enter" | "return" | "space" => {
                if let Some(row) = item {
                    self.command(row.2.clone(), window, cx);
                }
            }
            _ => {}
        }
    }

    pub(super) fn navigation_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if let Some(menu) = self.menu {
            self.menu_key(menu, key, mods.shift, window, cx);
            return true;
        }
        if key == "tab" {
            if let Some(dialog) = &self.dialog {
                let first = match dialog {
                    Dialog::Info(..) => self.keyboard.info.clone(),
                    Dialog::Password => self.password.focus_handle(cx),
                    Dialog::TextSize => self.font_input.focus_handle(cx),
                };
                if mods.shift && first.is_focused(window) {
                    self.keyboard.close.focus(window, cx);
                    return true;
                }
                if !mods.shift && self.keyboard.close.is_focused(window) {
                    first.focus(window, cx);
                    return true;
                }
            }
            tab(window, cx, mods.shift);
            return true;
        }
        if self.dialog.is_some() {
            return self.keyboard.info.is_focused(window)
                && scroll(&self.keyboard.info_scroll, key);
        }
        if key == "f10" {
            if mods.shift && self.paper.ready() {
                self.paper_menu_position = self
                    .paper
                    .bounds
                    .get()
                    .map(|b| b.center())
                    .unwrap_or_default();
                self.show_menu(Menu::Paper, false, window, cx);
            } else {
                self.keyboard.bar[0].focus(window, cx);
            }
            return true;
        }
        if key == "f6" && self.view.count > 0 {
            if self.paper_focus.is_focused(window) {
                self.body_focus.focus(window, cx);
            } else {
                self.paper_focus.focus(window, cx);
            }
            return true;
        }
        let focused_menu = MENUS
            .iter()
            .map(|&(menu, _)| menu)
            .chain([Menu::Zoom, Menu::Ocr])
            .find(|menu| menu.focus(&self.keyboard).is_focused(window));
        if let Some(menu) = focused_menu {
            match key {
                "up" | "down" => self.show_menu(menu, key == "up", window, cx),
                "left" | "right" if menu.bar_index().is_some() => {
                    self.keyboard.bar[step(menu.bar_index().unwrap(), MENUS.len(), key == "left")]
                        .focus(window, cx);
                }
                "escape" => self.restore_reading_focus(window, cx),
                _ => return false,
            }
            return true;
        }
        if self.keyboard.splitter.is_focused(window) {
            self.split = match key {
                "left" => (self.split - 0.05).max(0.2),
                "right" => (self.split + 0.05).min(0.8),
                "home" => 0.2,
                "end" => 0.8,
                "enter" | "space" => 0.5,
                _ => return false,
            };
            return true;
        }
        if self.comments.focused(window) {
            return self.comment_key(key, window, cx);
        }
        let paper = self.paper_focus.is_focused(window);
        let body = self.body_focus.is_focused(window);
        if mods.shift && (paper || body) && matches!(key, "left" | "right" | "home" | "end") {
            if paper {
                let (a, b) = extend(&self.view.source, self.paper_text_range(), key);
                self.select_paper_text(a, b);
                if self.reader.source_has_selection_geometry(&self.view.source)
                    && let Some(rect) = self
                        .reader
                        .selection_rects(
                            self.view.source.floor_char_boundary(b.saturating_sub(1)),
                            self.view.source.ceil_char_boundary(
                                b.saturating_add(1).min(self.view.source.len()),
                            ),
                        )
                        .first()
                {
                    self.paper.reveal(*rect);
                }
            } else {
                let (a, b) = extend(self.body(), self.body_selection, key);
                self.body_selection = Some((a, b));
                if let Some(pos) = self.body_layout.position_for_index(b) {
                    let bounds = self.body_scroll.bounds();
                    if pos.y < bounds.top()
                        || pos.y + self.body_layout.line_height() > bounds.bottom()
                    {
                        self.body_scroll.set_offset(
                            self.body_scroll.offset() + point(px(0.), bounds.center().y - pos.y),
                        );
                    }
                }
            }
            return true;
        }
        if body && scroll(&self.body_scroll, key) {
            return true;
        }
        if paper {
            match key {
                "home" => self.paper.scroll_to(point(px(0.), px(0.))),
                "end" => self.paper.scroll_to(point(self.paper.pan.x, px(f32::MAX))),
                "left" | "right" if mods.alt => self.paper.scroll_to(
                    self.paper.pan + point(px(if key == "left" { -50. } else { 50. }), px(0.)),
                ),
                _ => return false,
            }
            return true;
        }
        false
    }

    pub(super) fn restore_reading_focus(&self, window: &mut Window, cx: &mut App) {
        if self.view.count == 0 {
            self.keyboard.open.focus(window, cx);
        } else {
            self.keyboard
                .reading
                .as_ref()
                .unwrap_or(&self.paper_focus)
                .focus(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[gpui::test]
    fn file_dialog_shortcuts_require_a_native_window(cx: &mut TestAppContext) {
        let (reader, changes) = Reader::for_viewport(PathBuf::new()).unwrap();
        cx.update(crate::input::bind);
        let window = cx.add_window(|w, cx| Viewer::new(reader, changes, None, w, cx));
        let modifier = if cfg!(windows) { "ctrl" } else { "cmd" };
        let unavailable = raw_window_handle::HandleError::NotSupported.to_string();
        for (key, kind) in [("o", FileKind::Pdf), (",", FileKind::Model)] {
            cx.simulate_keystrokes(window.into(), &format!("{modifier}-{key}"));
            cx.read(|cx| {
                let viewer = window.read(cx).unwrap();
                assert!(matches!(&viewer.dialog, Some(Dialog::Info(title, error))
                    if *title == kind.title() && error == &unavailable));
                assert!(!viewer.file_dialog_open);
                assert!(viewer.path.is_none());
            });
            cx.simulate_keystrokes(window.into(), "escape");
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires a Windows graphics session"]
    fn tab_cycles_in_viewer_and_modal_dialogs() {
        use std::rc::Rc;
        let (reader, changes) = Reader::for_viewport(PathBuf::new()).unwrap();
        Application::with_platform(Rc::new(gpui_windows::WindowsPlatform::new(false).unwrap()))
            .run(move |cx| {
                crate::input::bind(cx);
                let options = WindowOptions {
                    show: false,
                    focus: false,
                    ..Default::default()
                };
                let handle = cx
                    .open_window(options, |w, cx| {
                        cx.new(|cx| Viewer::new(reader, changes, None, w, cx))
                    })
                    .unwrap();
                let key = |cx: &mut App, name: &'static str| {
                    cx.update_window(handle.into(), |_, w, cx| {
                        let keystroke = Keystroke::parse(name).unwrap();
                        w.dispatch_keystroke(keystroke.clone(), cx);
                        w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
                        w.draw(cx).clear(cx);
                        w.focused(cx).unwrap()
                    })
                    .unwrap()
                };
                let cycle = |cx: &mut App| {
                    let first = cx
                        .update_window(handle.into(), |_, w, cx| {
                            w.draw(cx).clear(cx);
                            w.focused(cx).unwrap()
                        })
                        .unwrap();
                    let mut stops = vec![first];
                    loop {
                        let next = key(cx, "tab");
                        if next == stops[0] {
                            break;
                        }
                        assert!(!stops.contains(&next) && stops.len() < 64);
                        stops.push(next);
                    }
                    for expected in stops.iter().rev() {
                        assert_eq!(key(cx, "shift-tab"), *expected);
                    }
                    stops
                };
                let main = cycle(cx);
                assert!(main.len() >= MENUS.len() + 3);
                handle
                    .update(cx, |v, w, cx| {
                        v.view.page = 1;
                        v.view.count = 2;
                        v.view.source = "Read only".into();
                        v.view.translation = "読み取り専用".into();
                        v.paper_focus.focus(w, cx);
                        cx.notify();
                    })
                    .unwrap();
                let reading = cycle(cx);
                assert!(reading.len() > main.len());
                assert_eq!(key(cx, "f6"), handle.read(cx).unwrap().body_focus);
                for input in [
                    "shift-right",
                    "ctrl-a",
                    "ctrl-x",
                    "delete",
                    "backspace",
                    "ctrl-z",
                    "a",
                ] {
                    key(cx, input);
                }
                assert_eq!(handle.read(cx).unwrap().body(), "読み取り専用");
                assert_eq!(key(cx, "f6"), handle.read(cx).unwrap().paper_focus);
                key(cx, "shift-right");
                assert_eq!(handle.read(cx).unwrap().copy_paper_selection(), "R");
                key(cx, "ctrl-a");
                assert_eq!(handle.read(cx).unwrap().copy_paper_selection(), "Read only");
                key(cx, "f10");
                key(cx, "right");
                key(cx, "right");
                key(cx, "down");
                for _ in 0..5 {
                    key(cx, "down");
                }
                key(cx, "enter");
                assert!(matches!(
                    handle.read(cx).unwrap().dialog,
                    Some(Dialog::TextSize)
                ));
                let dialog = cycle(cx);
                assert_eq!(dialog.len(), 3);
                assert!(dialog.iter().all(|stop| !reading.contains(stop)));
                key(cx, "escape");
                assert!(handle.read(cx).unwrap().dialog.is_none());
                cx.quit();
            });
    }

    #[test]
    fn selection_moves_whole_characters_without_modifying_text() {
        let text = "a\u{301}日";
        let first = extend(text, None, "right");
        assert_eq!(first, (0, 3));
        assert_eq!(extend(text, Some(first), "end"), (0, text.len()));
        assert_eq!(
            extend(text, Some((usize::MAX, usize::MAX)), "left"),
            (text.len(), 3)
        );
        assert_eq!(step(0, 3, true), 2);
        assert_eq!(step(2, 3, false), 0);
    }
}
