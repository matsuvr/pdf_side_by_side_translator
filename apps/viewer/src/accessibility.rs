use gpui::{
    accesskit::{self, ActionData, Node, NodeId, TextPosition, TextSelection},
    prelude::*,
    *,
};
use std::{cell::RefCell, rc::Rc};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub background: u32,
    pub surface: u32,
    pub paper: u32,
    pub ink: u32,
    pub muted: u32,
    pub border: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub hover: u32,
    pub selection: u32,
    pub selected_text: u32,
    pub error: u32,
    pub high_contrast: bool,
}

impl Palette {
    const LIGHT: Self = Self {
        background: 0xf3f3f3,
        surface: 0xfafafa,
        paper: 0xf7f7f7,
        ink: 0x1a1a1a,
        muted: 0x555555,
        border: 0x838383,
        accent: 0x0055a6,
        on_accent: 0xffffff,
        hover: 0xe2edfa,
        selection: 0xafd8ff,
        selected_text: 0x1a1a1a,
        error: 0x981914,
        high_contrast: false,
    };

    pub fn current() -> Self {
        #[cfg(windows)]
        {
            use windows_sys::Win32::{
                Graphics::Gdi::{
                    COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
                    GetSysColor,
                },
                UI::{
                    Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
                    WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW},
                },
            };
            let mut settings = HIGHCONTRASTW {
                cbSize: size_of::<HIGHCONTRASTW>() as u32,
                ..Default::default()
            };
            let ok = unsafe {
                SystemParametersInfoW(
                    SPI_GETHIGHCONTRAST,
                    settings.cbSize,
                    (&raw mut settings).cast(),
                    0,
                )
            };
            if ok != 0 && settings.dwFlags & HCF_HIGHCONTRASTON != 0 {
                let color = |index| unsafe { GetSysColor(index) }.swap_bytes() >> 8;
                return Self::contrast(
                    color(COLOR_WINDOW),
                    color(COLOR_WINDOWTEXT),
                    color(COLOR_HIGHLIGHT),
                    color(COLOR_HIGHLIGHTTEXT),
                );
            }
        }
        Self::LIGHT
    }

    #[cfg(any(windows, test))]
    fn contrast(background: u32, ink: u32, selection: u32, selected_text: u32) -> Self {
        Self {
            background,
            surface: background,
            paper: background,
            ink,
            muted: ink,
            border: ink,
            accent: ink,
            on_accent: background,
            hover: background,
            selection,
            selected_text,
            error: ink,
            high_contrast: true,
        }
    }

    pub fn highlight(self) -> HighlightStyle {
        HighlightStyle {
            color: Some(rgb(self.selected_text).into()),
            background_color: Some(rgb(self.selection).into()),
            ..Default::default()
        }
    }
}

pub(crate) trait AccessibleControl {
    fn keyboard_button(self, colors: Palette, enabled: bool) -> Self;
    fn disabled_action(self) -> Self;
    fn focus_ring(self, colors: Palette) -> Self;
    fn live_status(self, message: impl Into<SharedString>) -> Self;
}

impl AccessibleControl for Stateful<Div> {
    fn keyboard_button(self, colors: Palette, enabled: bool) -> Self {
        if enabled {
            self.focusable().tab_stop(true).focus_ring(colors)
        } else {
            self.disabled_action()
                .border_1()
                .border_color(rgb(colors.border))
        }
    }

    fn disabled_action(self) -> Self {
        self.border_dashed().a11y_synthetic_children(|tree| {
            let node = tree.parent_node();
            node.add_action(AccessibleAction::Click);
            node.set_disabled();
        })
    }

    fn focus_ring(self, colors: Palette) -> Self {
        self.focus(move |style| style.border_2().border_color(rgb(colors.accent)))
    }

    fn live_status(self, message: impl Into<SharedString>) -> Self {
        self.role(Role::Status)
            .aria_label(message)
            .a11y_synthetic_children(|tree| {
                tree.parent_node().set_live(accesskit::Live::Polite);
            })
    }
}

pub(crate) fn tab(window: &mut Window, cx: &mut App, reverse: bool) {
    if reverse {
        window.focus_prev(cx);
    } else {
        window.focus_next(cx);
    }
}

struct Run {
    id: NodeId,
    start: usize,
    offsets: Vec<usize>,
}

impl Run {
    fn position(&self, byte: usize) -> TextPosition {
        TextPosition {
            node: self.id,
            character_index: self
                .offsets
                .partition_point(|&offset| offset <= byte.saturating_sub(self.start))
                .saturating_sub(1),
        }
    }

    fn byte(&self, position: TextPosition) -> Option<usize> {
        if self.id != position.node {
            return None;
        }
        self.offsets
            .get(position.character_index)
            .map(|&offset| self.start + offset)
    }
}

fn run_offsets(line: &str) -> Vec<usize> {
    let mut offsets = Vec::new();
    for (start, cluster) in line.grapheme_indices(true) {
        if cluster.len() <= u8::MAX as usize {
            offsets.push(start);
        } else {
            offsets.extend(cluster.char_indices().map(|(i, _)| start + i));
        }
    }
    offsets.push(line.len());
    offsets
}

/// Exposes text ranges to UI Automation without granting an edit action to a document.
pub(crate) fn with_text(
    element: Stateful<Div>,
    text: impl AsRef<str> + 'static,
    selection: Option<(usize, usize)>,
    read_only: bool,
    mut select: impl FnMut(usize, usize, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let runs = Rc::new(RefCell::new(Vec::<Run>::new()));
    let mapping = runs.clone();
    element
        .on_a11y_action(
            AccessibleAction::SetTextSelection,
            move |data, window, cx| {
                if let Some(ActionData::SetTextSelection(range)) = data {
                    let runs = mapping.borrow();
                    let byte = |pos| runs.iter().find_map(|run| run.byte(pos));
                    if let (Some(anchor), Some(focus)) = (byte(range.anchor), byte(range.focus)) {
                        select(anchor, focus, window, cx);
                    }
                }
            },
        )
        .a11y_synthetic_children(move |tree| {
            let text = text.as_ref();
            if read_only {
                tree.parent_node().set_read_only();
            }
            let mut runs = runs.borrow_mut();
            let mut start = 0;
            for line in text
                .split_inclusive('\n')
                .chain((text.is_empty() || text.ends_with('\n')).then_some(""))
            {
                let offsets = run_offsets(line);
                let count = offsets.len() - 1;
                let mut words = line
                    .unicode_word_indices()
                    .map(|(byte, _)| offsets.partition_point(|&i| i < byte))
                    .peekable();
                let mut previous = None;
                for first in (0..count.max(1)).step_by(256) {
                    let last = (first + 256).min(count);
                    let base = offsets[first];
                    let id = tree.synthetic_node_id(runs.len());
                    let mut run = Node::new(Role::TextRun);
                    run.set_value(&line[base..offsets[last]]);
                    let offsets: Vec<_> = offsets[first..=last].iter().map(|i| i - base).collect();
                    run.set_character_lengths(
                        offsets
                            .windows(2)
                            .map(|w| (w[1] - w[0]) as u8)
                            .collect::<Vec<_>>(),
                    );
                    let mut starts = Vec::new();
                    while let Some(index) = words.next_if(|&index| index < last) {
                        starts.push((index - first) as u8);
                    }
                    run.set_word_starts(starts);
                    if let Some(prev) = previous {
                        run.set_previous_on_line(prev);
                    }
                    if last < count {
                        run.set_next_on_line(tree.synthetic_node_id(runs.len() + 1));
                    }
                    tree.push_child(id, run);
                    previous = Some(id);
                    runs.push(Run {
                        id,
                        start: start + base,
                        offsets,
                    });
                }
                start += line.len();
            }
            if let Some((anchor, focus)) = selection {
                let at = |byte| {
                    runs[runs
                        .partition_point(|run| run.start <= byte)
                        .saturating_sub(1)]
                    .position(byte)
                };
                tree.parent_node().set_text_selection(TextSelection {
                    anchor: at(anchor),
                    focus: at(focus),
                });
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn text_positions_follow_graphemes_and_utf8_boundaries() {
        let text = "日e\u{301}👩‍💻\r\n";
        let run = Run {
            id: NodeId(1),
            start: 11,
            offsets: run_offsets(text),
        };
        assert_eq!(run.offsets, [0, 3, 6, 17, 19]);
        for &offset in &run.offsets {
            assert_eq!(run.byte(run.position(11 + offset)), Some(11 + offset));
        }
        assert_eq!(run.position(usize::MAX).character_index, 4);
        assert_eq!(run_offsets(""), [0]);
    }

    #[::core::prelude::v1::test]
    fn text_contrast_meets_store_minimum() {
        let luminance = |rgb: u32| {
            let channel = |shift: u32| {
                let v = ((rgb >> shift) & 255) as f64 / 255.;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        };
        let check = |fg, bg| {
            let (a, b) = (luminance(fg), luminance(bg));
            assert!(
                (a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5,
                "{fg:06x} on {bg:06x}"
            );
        };
        for p in [Palette::LIGHT, Palette::contrast(0, 0xffffff, 0xffff00, 0)] {
            for bg in [p.background, p.surface, p.paper, p.hover] {
                for fg in [p.ink, p.muted, p.accent, p.error] {
                    check(fg, bg);
                }
            }
            check(p.on_accent, p.accent);
            check(p.selected_text, p.selection);
        }
    }
}
