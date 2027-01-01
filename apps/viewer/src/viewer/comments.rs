use super::*;
use pdf_reader::CommentView;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum CommentSide {
    Original,
    Translated,
}

impl CommentSide {
    fn label(self, row: &CommentView) -> &str {
        match self {
            Self::Original => &row.original.source,
            Self::Translated => row.translated_label(),
        }
    }
}

struct Selected {
    index: usize,
    side: CommentSide,
    layout: TextLayout,
    start: usize,
    end: usize,
}

impl Selected {
    fn range(&self) -> Range<usize> {
        self.start.min(self.end)..self.start.max(self.end)
    }
}

pub(super) struct CommentPanes {
    focus: [FocusHandle; 2],
    scroll: [ScrollHandle; 2],
    selected: Option<Selected>,
    pub(super) dragging: bool,
}

impl CommentPanes {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            scroll: Default::default(),
            selected: None,
            dragging: false,
        }
    }

    pub(super) fn reset(&mut self) {
        self.selected = None;
        self.dragging = false;
        self.scroll = Default::default();
    }

    pub(super) fn focused(&self, window: &Window) -> bool {
        self.focused_side(window).is_some()
    }

    fn focused_side(&self, window: &Window) -> Option<CommentSide> {
        [CommentSide::Original, CommentSide::Translated]
            .into_iter()
            .find(|&side| self.focus[side as usize].is_focused(window))
    }

    pub(super) fn anchors(&self, view: &View) -> Arc<[PdfRect]> {
        self.selected
            .as_ref()
            .and_then(|s| view.comments.get(s.index))
            .map(|c| c.original.rects.clone())
            .unwrap_or_default()
    }

    pub(super) fn copy(&self, view: &View, window: &Window) -> String {
        let (Some(s), Some(side)) = (&self.selected, self.focused_side(window)) else {
            return String::new();
        };
        let Some(row) = view.comments.get(s.index) else {
            return String::new();
        };
        let text = side.label(row);
        if s.side != side || s.start == s.end {
            text
        } else {
            text.get(s.range()).unwrap_or_default()
        }
        .to_owned()
    }

    pub(super) fn select_all(&mut self, view: &View, window: &Window) {
        let Some(side) = self.focused_side(window) else {
            return;
        };
        if let Some(s) = &mut self.selected
            && let Some(row) = view.comments.get(s.index)
        {
            s.side = side;
            s.start = 0;
            s.end = side.label(row).len();
        }
    }

    pub(super) fn drag(&mut self, position: Point<Pixels>) -> bool {
        if self.dragging
            && let Some(s) = &mut self.selected
        {
            s.end = s.layout.index_for_position(position).unwrap_or_else(|i| i);
            return true;
        }
        false
    }
}

impl Viewer {
    fn select_comment(
        &mut self,
        side: CommentSide,
        index: usize,
        layout: TextLayout,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.view.comments.get(index) else {
            return;
        };
        self.comments.selected = Some(Selected {
            index,
            side,
            layout,
            start: offset,
            end: offset,
        });
        self.comments.focus[side as usize].focus(window, cx);
        for scroll in &self.comments.scroll {
            scroll.scroll_to_item(index);
        }
        if let Some(&anchor) = row.original.rects.first() {
            self.paper.reveal(anchor);
            self.paper.request_frame(window);
        }
        cx.notify();
    }

    pub(super) fn comment_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(last) = self.view.comments.len().checked_sub(1) else {
            return false;
        };
        let side = if self.comments.focus[0].is_focused(window) {
            CommentSide::Original
        } else {
            CommentSide::Translated
        };
        let current = self.comments.selected.as_ref().map(|s| s.index);
        let index = match key {
            "home" => 0,
            "end" => last,
            "up" => current.map_or(last, |i| i.saturating_sub(1)),
            "down" => current.map_or(0, |i| (i + 1).min(last)),
            "enter" | "space" => current.unwrap_or(0),
            _ => return false,
        };
        self.select_comment(side, index, TextLayout::default(), 0, window, cx);
        true
    }

    pub(super) fn comment_pane(&mut self, side: CommentSide, cx: &mut Context<Self>) -> AnyElement {
        let colors = self.colors;
        let (title, id) = match side {
            CommentSide::Original => ("原文コメント", "original-comments"),
            CommentSide::Translated => ("コメントの訳", "translated-comments"),
        };
        let mut list = div()
            .id(id)
            .role(Role::ListBox)
            .a11y_synthetic_children(|tree| tree.parent_node().set_clips_children())
            .aria_label(title)
            .focus_ring(colors)
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&self.comments.scroll[side as usize])
            .track_focus(&self.comments.focus[side as usize]);
        for (index, row) in self.view.comments.iter().enumerate() {
            let original = row.original.source.clone();
            let active = self.comments.selected.as_mut().filter(|s| s.index == index);
            let selected = active.is_some();
            let label = side.label(row);
            let partial = if side == CommentSide::Translated && row.phase == Phase::Partial {
                " 一部未翻訳"
            } else {
                ""
            };
            let active_text = active.filter(|s| s.side == side);
            let highlight = active_text
                .as_ref()
                .map(|s| s.range())
                .filter(|r| !r.is_empty() && label.get(r.clone()).is_some())
                .map(|r| (r, colors.highlight()));
            let text = StyledText::new(label.to_owned()).with_highlights(highlight);
            let layout = text.layout().clone();
            if let Some(s) = active_text {
                s.layout = layout.clone();
            }
            list = list.child(
                div()
                    .id((id, index))
                    .role(Role::ListBoxOption)
                    .aria_label(format!("{} {}{} {}", title, index + 1, partial, label))
                    .aria_selected(selected)
                    .when(selected, |d| {
                        d.aria_active_descendant()
                            .border_l_2()
                            .border_color(rgb(colors.accent))
                    })
                    .on_a11y_action(AccessibleAction::Click, {
                        let entity = cx.entity();
                        let layout = layout.clone();
                        move |_, window, cx| {
                            entity.update(cx, |v, cx| {
                                v.select_comment(side, index, layout.clone(), 0, window, cx)
                            })
                        }
                    })
                    .px(px(9.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(rgb(colors.border))
                    .cursor_pointer()
                    .bg(rgb(if selected {
                        colors.hover
                    } else {
                        colors.surface
                    }))
                    .hover(move |d| d.bg(rgb(colors.hover)))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(colors.muted))
                            .child(format!(
                                "#{}{}{}",
                                index + 1,
                                if selected { " 選択中" } else { "" },
                                partial
                            )),
                    )
                    .child(text)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, e: &MouseDownEvent, window, cx| {
                            if !v
                                .view
                                .comments
                                .get(index)
                                .is_some_and(|r| Arc::ptr_eq(&r.original.source, &original))
                            {
                                return;
                            }
                            let offset =
                                layout.index_for_position(e.position).unwrap_or_else(|i| i);
                            v.select_comment(side, index, layout.clone(), offset, window, cx);
                            v.comments.dragging = true;
                        }),
                    ),
            );
        }
        div()
            .w(relative(0.34))
            .max_w(px(280.))
            .flex_shrink_0()
            .min_w(px(0.))
            .border_l_1()
            .border_color(rgb(colors.border))
            .flex()
            .flex_col()
            .text_size(px(self.font_points * 4. / 3.))
            .line_height(px(self.font_points * 1.86))
            .child(
                div()
                    .px(px(9.))
                    .py(px(5.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(13.))
                    .child(title),
            )
            .child(list)
            .into_any_element()
    }
}

#[cfg(all(test, windows))]
#[::core::prelude::v1::test]
#[ignore = "requires Windows graphics and PDF_READER_TEST_MODEL"]
fn clicking_original_and_translated_rows_reveals_their_pdf_anchors() {
    use std::{rc::Rc, time::Instant};

    let model = std::env::var_os("PDF_READER_TEST_MODEL").unwrap();
    let (reader, changes) = Reader::for_viewport(model.into()).unwrap();
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/P16-comments.pdf");
    reader.open(path, String::new());
    let start = Instant::now();
    loop {
        if let Some(v) = reader.view(u64::MAX)
            && v.comments.len() == 3
            && v.comments.iter().all(|c| c.phase == Phase::Ready)
        {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "comment translations did not finish"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let app =
        Application::with_platform(Rc::new(gpui_windows::WindowsPlatform::new(false).unwrap()));
    app.run(move |cx| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1120.), px(780.)),
                cx,
            ))),
            focus: false,
            ..Default::default()
        };
        let handle = cx
            .open_window(options, |window, cx| {
                cx.new(|cx| {
                    let mut v = Viewer::new(reader, changes, None, window, cx);
                    v.update_view(window, cx);
                    v.set_zoom(Zoom::Manual(3.));
                    v
                })
            })
            .unwrap();
        cx.update_window(handle.into(), |_, w, cx| w.draw(cx).clear(cx))
            .unwrap();
        for (side, index) in [(CommentSide::Translated, 1), (CommentSide::Original, 0)] {
            handle
                .update(cx, |v, _, cx| {
                    v.paper.scroll_to(point(px(10_000.), px(10_000.)));
                    cx.notify();
                })
                .unwrap();
            cx.update_window(handle.into(), |_, w, cx| w.draw(cx).clear(cx))
                .unwrap();
            let v = handle.read(cx).unwrap();
            let anchor = v.view.comments[index].original.rects[0];
            let before = v.paper.projection().unwrap().rect(anchor).center();
            assert!(!v.paper.bounds.get().unwrap().contains(&before));
            let list = &v.comments.scroll[side as usize];
            let position = list.bounds_for_item(index).unwrap().center() + list.offset();
            assert!(
                list.bounds().contains(&position),
                "row {index} at {position:?} outside list {:?}",
                list.bounds()
            );
            cx.update_window(handle.into(), |_, w, cx| {
                w.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        position,
                        modifiers: Modifiers::none(),
                        button: MouseButton::Left,
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                w.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position,
                        modifiers: Modifiers::none(),
                        button: MouseButton::Left,
                        click_count: 1,
                    }),
                    cx,
                );
                w.draw(cx).clear(cx);
            })
            .unwrap();
            let v = handle.read(cx).unwrap();
            let selected = v.comments.selected.as_ref().unwrap();
            assert!(selected.index == index && selected.side == side);
            let anchors = v.comments.anchors(&v.view);
            assert_eq!(anchors, v.view.comments[index].original.rects);
            let point = v.paper.projection().unwrap().rect(anchors[0]).center();
            assert!(v.paper.bounds.get().unwrap().contains(&point));
        }
        handle
            .update(cx, |v, w, cx| {
                v.navigate(3, w, cx);
                assert!(v.view.comments.is_empty() && v.comments.selected.is_none());
            })
            .unwrap();
        cx.quit();
    });
}
