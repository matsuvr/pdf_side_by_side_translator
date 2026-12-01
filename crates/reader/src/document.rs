use hayro::{
    RenderCache, RenderSettings,
    hayro_interpret::{
        self as pdf, font::GlyphRun, hayro_cmap::BfString, util::{RectExt, TransformExt},
    },
    hayro_syntax::{DecryptionError, LoadPdfError, Pdf, page::Page},
    kurbo::{Affine, BezPath, Point, Rect, Shape},
    vello_cpu::{self, PixmapMut, RenderContext, color::palette::css::WHITE},
};
use std::{path::Path, sync::Arc};
use unicode_normalization::UnicodeNormalization;

mod comments;
pub use comments::PdfComment;

pub const SOURCE_LIMIT: usize = 256 * 1024;

pub enum OpenError {
    Password,
    Message(String),
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PdfRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl PdfRect {
    fn from_bounds(x0: f64, y0: f64, x1: f64, y1: f64) -> Self {
        Self {
            x: x0.min(x1),
            y: y0.min(y1),
            width: (x1 - x0).abs(),
            height: (y1 - y0).abs(),
        }
    }
    fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = (self.x + self.width).max(other.x + other.width);
        let y1 = (self.y + self.height).max(other.y + other.height);
        Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        }
    }
    fn distance_sq(self, px: f64, py: f64) -> f64 {
        let dx = if px < self.x {
            self.x - px
        } else if px > self.x + self.width {
            px - (self.x + self.width)
        } else {
            0.0
        };
        let dy = if py < self.y {
            self.y - py
        } else if py > self.y + self.height {
            py - (self.y + self.height)
        } else {
            0.0
        };
        dx * dx + dy * dy
    }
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
    pub fn hit_test(&self, x: f64, y: f64, require_near: bool) -> Option<usize> {
        if self.pieces.is_empty() {
            return None;
        }
        let (best_idx, best_dist_sq) = self
            .pieces
            .iter()
            .enumerate()
            .map(|(i, p)| (i, p.rect.distance_sq(x, y)))
            .min_by(|a, b| a.1.total_cmp(&b.1))?;
        let piece = &self.pieces[best_idx];
        if require_near {
            let threshold = (piece.rect.height * 1.5).max(18.0);
            if best_dist_sq > threshold * threshold {
                return None;
            }
        }
        let slice = self.text.get(piece.byte_start..piece.byte_end).unwrap_or("");
        let char_count = slice.chars().count();
        if char_count <= 1 || piece.rect.width <= 0.0 {
            let mid = piece.rect.x + piece.rect.width * 0.5;
            return Some(if x <= mid {
                piece.byte_start
            } else {
                piece.byte_end
            });
        }
        let ratio = ((x - piece.rect.x) / piece.rect.width).clamp(0.0, 1.0);
        let char_idx = (ratio * char_count as f64).round() as usize;
        let offset = slice
            .char_indices()
            .nth(char_idx)
            .map(|(i, _)| piece.byte_start + i)
            .unwrap_or(piece.byte_end);
        Some(offset)
    }

    fn clamp_boundary(&self, idx: usize) -> usize {
        let mut i = idx.min(self.text.len());
        while i > 0 && !self.text.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    pub fn selection_text(&self, a: usize, b: usize) -> String {
        let lo = self.clamp_boundary(a.min(b));
        let hi = self.clamp_boundary(a.max(b));
        self.text.get(lo..hi).unwrap_or("").to_owned()
    }

    pub fn selection_rects(&self, a: usize, b: usize) -> Vec<PdfRect> {
        let lo = self.clamp_boundary(a.min(b));
        let hi = self.clamp_boundary(a.max(b));
        if lo >= hi || self.pieces.is_empty() {
            return Vec::new();
        }
        let mut raw = Vec::new();
        for piece in &self.pieces {
            if piece.byte_end <= lo || piece.byte_start >= hi {
                continue;
            }
            if piece.rect.width <= 0.0 || piece.rect.height <= 0.0 {
                continue;
            }
            let mut r = piece.rect;
            if piece.byte_start < lo || piece.byte_end > hi {
                let total = (piece.byte_end - piece.byte_start).max(1) as f64;
                let f0 = lo.saturating_sub(piece.byte_start) as f64 / total;
                let f1 = (hi.min(piece.byte_end) - piece.byte_start) as f64 / total;
                r = PdfRect {
                    x: r.x + r.width * f0,
                    y: r.y,
                    width: r.width * (f1 - f0).max(0.05),
                    height: r.height,
                };
            }
            raw.push(r);
        }
        merge_line_rects(raw)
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
        if match_case {
            if backwards {
                let limit = self.clamp_boundary(cursor);
                let start = self.text[..limit].rfind(query)?;
                Some((start, start + query.len()))
            } else {
                let start = self.clamp_boundary(cursor);
                let rel = self.text[start..].find(query)?;
                let abs = start + rel;
                Some((abs, abs + query.len()))
            }
        } else {
            let needle = query.to_lowercase();
            let mut lower = String::with_capacity(self.text.len());
            let mut map: Vec<(usize, usize)> = Vec::with_capacity(self.text.len());
            for (orig_start, ch) in self.text.char_indices() {
                let orig_end = orig_start + ch.len_utf8();
                for lc in ch.to_lowercase() {
                    let len = lc.len_utf8();
                    lower.push(lc);
                    for _ in 0..len {
                        map.push((orig_start, orig_end));
                    }
                }
            }
            if lower.is_empty() || needle.is_empty() {
                return None;
            }
            let lower_cursor = if cursor >= self.text.len() {
                lower.len()
            } else {
                map.iter()
                    .position(|&(orig_s, _)| orig_s >= cursor)
                    .unwrap_or(lower.len())
            };
            let found = if backwards {
                lower[..lower_cursor].rfind(&needle)
            } else {
                lower[lower_cursor..].find(&needle).map(|r| lower_cursor + r)
            }?;
            let orig_start = map[found].0;
            let orig_end = map[found + needle.len() - 1].1;
            Some((orig_start, orig_end))
        }
    }
}

fn merge_line_rects(rects: Vec<PdfRect>) -> Vec<PdfRect> {
    let mut merged: Vec<PdfRect> = Vec::with_capacity(rects.len());
    for r in rects {
        if let Some(last) = merged.last_mut() {
            let top = last.y.max(r.y);
            let bottom = (last.y + last.height).min(r.y + r.height);
            let overlap = bottom - top;
            let min_h = last.height.min(r.height).max(1.0);
            let gap = r.x - (last.x + last.width);
            if overlap >= min_h * 0.45 && gap >= -min_h * 0.5 && gap <= min_h * 1.2 {
                *last = last.union(r);
                continue;
            }
        }
        merged.push(r);
    }
    merged
}

pub struct Document(Pdf, pdf::InterpreterSettings);

pub struct PageImage {
    pub size: (f64, f64),
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl PageImage {
    pub fn png(&self) -> Result<Arc<[u8]>, String> {
        encode_png(&self.rgba, self.width, self.height).map(Into::into)
    }
}

/// The cache borrows PDF resources and stays on the raster worker for this document.
pub struct PageRenderer<'a> {
    document: &'a Document,
    cache: RenderCache<'a>,
}

impl PageRenderer<'_> {
    /// Render an unrotated PDF region into a display-oriented, tightly packed RGBA buffer.
    pub fn render(
        &self,
        index: usize,
        rect: PdfRect,
        scale: f64,
        rotation: i32,
    ) -> Result<PageImage, String> {
        let page = self.document.page(index)?;
        if !scale.is_finite()
            || scale <= 0.0
            || ![rect.x, rect.y, rect.width, rect.height]
                .iter()
                .all(|n| n.is_finite())
            || rect.width <= 0.0
            || rect.height <= 0.0
        {
            return Err("描画領域が不正です。".into());
        }
        // Keep a single upload bounded even on very large or high-DPI displays.
        let scale = scale.min(4096.0 / rect.width.max(rect.height));
        let w = (rect.width * scale).round().clamp(1., 4096.);
        let h = (rect.height * scale).round().clamp(1., 4096.);
        let (width, height, turn) = match rotation.rem_euclid(360) {
            0 => (w, h, Affine::IDENTITY),
            90 => (h, w, Affine::new([0., 1., -1., 0., h, 0.])),
            180 => (w, h, Affine::new([-1., 0., 0., -1., w, h])),
            270 => (h, w, Affine::new([0., -1., 1., 0., 0., w])),
            _ => return Err("ページの回転角が不正です。".into()),
        };
        let (width, height) = (width as u16, height as u16);
        let transform = turn
            * Affine::scale_non_uniform(w / rect.width, h / rect.height)
            * Affine::translate((-rect.x, -rect.y))
            * page.initial_transform(true).to_kurbo();
        let mut ctx = RenderContext::new(width, height);
        hayro::render_into(
            page,
            &self.cache,
            &self.document.1,
            &RenderSettings::default(),
            &mut ctx,
            transform,
        );
        ctx.flush();
        let mut rgba = vec![0; usize::from(width) * usize::from(height) * 4];
        ctx.render_with(
            PixmapMut::new(width, height, &mut rgba).unwrap(),
            &mut vello_cpu::Resources::default(),
            vello_cpu::RasterizerSettings {
                target_init: vello_cpu::TargetInit::Clear(WHITE),
                ..Default::default()
            },
        );
        Ok(PageImage {
            width: width.into(),
            height: height.into(),
            size: (rect.width, rect.height),
            rgba,
        })
    }
}

pub struct RenderedTile {
    pub png: Arc<[u8]>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Document {
    pub fn open(path: &Path, password: &str) -> Result<Self, OpenError> {
        profiling::scope!("PDF open and parse");
        // Deny concurrent writers on Windows so even a multi-GB sparse file
        // can be paged directly. On Unix an owned snapshot survives truncation.
        #[cfg(windows)]
        let data = {
            use std::os::windows::fs::OpenOptionsExt;
            let f = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(path)
                .map_err(|e| OpenError::Message(format!("PDFを開けません。{e}")))?;
            Arc::new(
                unsafe { memmap2::Mmap::map(&f) }.map_err(|e| OpenError::Message(e.to_string()))?,
            )
        };
        #[cfg(not(windows))]
        let data = std::fs::read(path).map_err(|e| OpenError::Message(e.to_string()))?;
        let pdf = Pdf::new_with_password(data, password).map_err(|e| match e {
            LoadPdfError::Decryption(DecryptionError::PasswordProtected) => OpenError::Password,
            _ => OpenError::Message("このPDFを読み込めません。".into()),
        })?;
        if pdf.pages().is_empty() {
            return Err(OpenError::Message("PDFにページがありません。".into()));
        }
        Ok(Self(pdf, crate::fonts::settings()))
    }
    pub fn count(&self) -> usize {
        self.0.pages().len()
    }
    fn page(&self, index: usize) -> Result<&Page<'_>, String> {
        self.0
            .pages()
            .get(index)
            .ok_or_else(|| "ページが見つかりません。".into())
    }
    pub fn page_size(&self, index: usize) -> Result<(f64, f64), String> {
        let (w, h) = self.page(index)?.render_dimensions();
        if !w.is_finite() || !h.is_finite() || w <= 0. || h <= 0. {
            return Err("ページの寸法を取得できません。".into());
        }
        Ok((w.into(), h.into()))
    }

    pub fn renderer(&self) -> PageRenderer<'_> {
        PageRenderer {
            document: self,
            cache: RenderCache::new(),
        }
    }

    pub fn image(&self, index: usize) -> Result<PageImage, String> {
        let (width, height) = self.page_size(index)?;
        let scale = (2048.0 / width.max(height)).min(3.0);
        if width * scale < 1. || height * scale < 1. {
            return Err("ページの縦横比を表示できません。".into());
        }
        self.renderer().render(
            index,
            PdfRect {
                width,
                height,
                ..Default::default()
            },
            scale,
            0,
        )
    }

    pub fn render_tile(
        &self,
        index: usize,
        scale: f64,
        rect_x_pt: f64,
        rect_y_pt: f64,
        rect_w_pt: f64,
        rect_h_pt: f64,
    ) -> Result<RenderedTile, String> {
        let page = self.page(index)?;
        let (pw, ph) = page.render_dimensions();
        let (pw, ph) = (f64::from(pw), f64::from(ph));
        if !scale.is_finite() || scale <= 0.0 || pw <= 0.0 || ph <= 0.0 {
            return Err("描画倍率が不正です。".into());
        }
        let x0 = rect_x_pt.clamp(0.0, pw);
        let y0 = rect_y_pt.clamp(0.0, ph);
        let x1 = (rect_x_pt + rect_w_pt).clamp(x0, pw);
        let y1 = (rect_y_pt + rect_h_pt).clamp(y0, ph);
        let rw = x1 - x0;
        let rh = y1 - y0;
        if rw <= 0.0 || rh <= 0.0 {
            return Err("描画領域が空です。".into());
        }
        // Cap tile raster dimensions to keep memory bounded even at 1600% zoom.
        let mut eff_scale = scale.min(32.0);
        let max_side = 2560.0;
        if rw * eff_scale > max_side {
            eff_scale = max_side / rw;
        }
        if rh * eff_scale > max_side {
            eff_scale = max_side / rh;
        }
        let rect = PdfRect {
            x: x0,
            y: y0,
            width: rw,
            height: rh,
        };
        let image = self.renderer().render(index, rect, eff_scale, 0)?;
        Ok(RenderedTile {
            png: image.png()?,
            x: x0,
            y: y0,
            width: rw,
            height: rh,
        })
    }

    pub fn layout(&self, index: usize) -> Result<PageLayout, String> {
        profiling::scope!("PDF text extraction and layout");
        let page = self.page(index)?;
        let crop = page.intersected_crop_box().to_kurbo().abs();
        let to_display = page.initial_transform(true).to_kurbo();
        let (pw, ph) = page.render_dimensions();
        let cache = pdf::InterpreterCache::new();
        let mut ctx =
            pdf::Context::new(Affine::IDENTITY, crop, &cache, page.xref(), self.1.clone());
        let mut device = TextDevice {
            crop,
            to_display,
            page_bounds: (f64::from(pw), f64::from(ph)),
            clips: Vec::new(),
            glyphs: Vec::new(),
            over_limit: false,
            marked: Vec::new(),
            replacement_bytes: 0,
        };
        pdf::interpret_page(page, &mut ctx, &mut device);
        if device.over_limit {
            return Err("本文が長すぎるため、このページの翻訳を省略しました。".into());
        }
        Ok(reading_order_layout(device.glyphs))
    }

    #[cfg(test)]
    pub fn text(&self, index: usize) -> Result<String, String> {
        Ok(self.layout(index)?.text.to_string())
    }
}

fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut png = Vec::new();
    let mut enc = png::Encoder::new(&mut png, width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.write_header()
        .and_then(|mut w| w.write_image_data(rgba))
        .map_err(|e| e.to_string())?;
    Ok(png)
}

struct Glyph {
    x: f64,
    y: f64,
    end: f64,
    size: f64,
    rect: PdfRect,
    text: String,
}

struct TextDevice {
    crop: Rect,
    to_display: Affine,
    page_bounds: (f64, f64),
    clips: Vec<Rect>,
    glyphs: Vec<Glyph>,
    over_limit: bool,
    marked: Vec<Option<(usize, String)>>,
    replacement_bytes: usize,
}

impl<'a> pdf::Device<'a> for TextDevice {
    fn begin_marked_content(
        &mut self,
        _: &[u8],
        properties: Option<&hayro::hayro_syntax::object::Dict<'_>>,
    ) {
        let replacement = properties
            .and_then(|dict| dict.get::<hayro::hayro_syntax::object::String<'_>>(b"ActualText"))
            .and_then(|s| {
                let bytes = s.as_bytes();
                self.replacement_bytes = self.replacement_bytes.saturating_add(bytes.len());
                if self.replacement_bytes > SOURCE_LIMIT * 2 {
                    self.over_limit = true;
                    return None;
                }
                if let Some(be) = bytes.strip_prefix(&[0xfe, 0xff]) {
                    let (pairs, remainder) = be.as_chunks::<2>();
                    if !remainder.is_empty() {
                        return None;
                    }
                    return char::decode_utf16(pairs.iter().copied().map(u16::from_be_bytes))
                        .collect::<Result<String, _>>()
                        .ok();
                }
                if let Some(utf8) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
                    return std::str::from_utf8(utf8).ok().map(str::to_owned);
                }
                const ACCENTS: [char; 8] = ['˘', 'ˇ', 'ˆ', '˙', '˝', '˛', '˚', '˜'];
                const SPECIAL: [char; 32] = [
                    '•', '†', '‡', '…', '—', '–', 'ƒ', '⁄', '‹', '›', '−', '‰', '„', '“', '”', '‘',
                    '’', '‚', '™', 'ﬁ', 'ﬂ', 'Ł', 'Œ', 'Š', 'Ÿ', 'Ž', 'ı', 'ł', 'œ', 'š', 'ž',
                    '\u{fffd}',
                ];
                Some(
                    bytes
                        .iter()
                        .map(|&b| match b {
                            0x18..=0x1f => ACCENTS[usize::from(b - 0x18)],
                            0x80..=0x9f => SPECIAL[usize::from(b - 0x80)],
                            0xa0 => '€',
                            0x7f | 0xad => '\u{fffd}',
                            _ => char::from(b),
                        })
                        .collect(),
                )
            });
        self.marked
            .push(replacement.map(|text| (self.glyphs.len(), text)));
    }
    fn end_marked_content(&mut self) {
        if let Some(Some((start, text))) = self.marked.pop()
            && start < self.glyphs.len()
        {
            let end = self.glyphs[start..]
                .iter()
                .map(|g| g.end)
                .fold(f64::NEG_INFINITY, f64::max);
            let x = self.glyphs[start..]
                .iter()
                .map(|g| g.x)
                .fold(f64::INFINITY, f64::min);
            let rect = self.glyphs[start + 1..]
                .iter()
                .fold(self.glyphs[start].rect, |acc, g| acc.union(g.rect));
            self.glyphs.truncate(start + 1);
            self.glyphs[start].x = x;
            self.glyphs[start].end = end;
            self.glyphs[start].rect = rect;
            self.glyphs[start].text = text;
        }
    }
    fn draw_glyph_run(
        &mut self,
        run: &GlyphRun<'_, 'a>,
        props: pdf::DrawProps<'a>,
        _: &pdf::DrawMode,
    ) {
        for glyph in run.glyphs() {
            if self.glyphs.len() >= 65536 {
                self.over_limit = true;
                break;
            }
            let m = props.transform * glyph.transform();
            let Point { x, y } = m * Point::ORIGIN;
            let clip = self.clips.last().unwrap_or(&self.crop);
            if !clip.contains(Point::new(x, y)) {
                continue;
            }
            let [a, b, _, _, _, _] = m.as_coeffs();
            let advance = match &**glyph {
                pdf::font::Glyph::Outline(g) => g.advance_width(),
                pdf::font::Glyph::Type3(g) => g.advance_width(),
            }
            .unwrap_or(500.);
            let end = x + a * f64::from(advance);
            let adv = f64::from(advance).max(100.0);
            let corners = [
                self.to_display * (m * Point::new(0.0, -200.0)),
                self.to_display * (m * Point::new(adv, -200.0)),
                self.to_display * (m * Point::new(adv, 850.0)),
                self.to_display * (m * Point::new(0.0, 850.0)),
            ];
            let min_x = corners
                .iter()
                .map(|p| p.x)
                .fold(f64::INFINITY, f64::min)
                .clamp(0.0, self.page_bounds.0);
            let max_x = corners
                .iter()
                .map(|p| p.x)
                .fold(f64::NEG_INFINITY, f64::max)
                .clamp(0.0, self.page_bounds.0);
            let min_y = corners
                .iter()
                .map(|p| p.y)
                .fold(f64::INFINITY, f64::min)
                .clamp(0.0, self.page_bounds.1);
            let max_y = corners
                .iter()
                .map(|p| p.y)
                .fold(f64::NEG_INFINITY, f64::max)
                .clamp(0.0, self.page_bounds.1);
            let text = match glyph.as_unicode() {
                Some(BfString::Char(c)) => c.to_string(),
                Some(BfString::String(s)) => s,
                None => "\u{fffd}".into(),
            };
            self.glyphs.push(Glyph {
                x,
                y,
                end,
                size: (a.hypot(b) * 1000.).clamp(1., 300.),
                rect: PdfRect::from_bounds(min_x, min_y, max_x, max_y),
                text,
            });
        }
    }
    fn draw_path(&mut self, _: &BezPath, _: pdf::DrawProps<'a>, _: &pdf::DrawMode) {}
    fn draw_image(&mut self, _: pdf::Image<'a, '_>, _: pdf::ImageDrawProps<'a>) {}
    fn push_clip_path(&mut self, path: &pdf::ClipPath) {
        self.push_clip_rect(&path.path.bounding_box());
    }
    fn push_clip_rect(&mut self, rect: &Rect) {
        self.clips
            .push(self.clips.last().unwrap_or(&self.crop).intersect(*rect));
    }
    fn push_transparency_group(&mut self, _: f32, _: Option<pdf::SoftMask<'a>>, _: pdf::BlendMode) {
    }
    fn pop_clip(&mut self) {
        self.clips.pop();
    }
    fn pop_transparency_group(&mut self) {}
}

struct Fragment {
    text: String,
    rect: Option<PdfRect>,
}

struct Span {
    x: f64,
    fragments: Vec<Fragment>,
}

fn span_fragments(line: &[Glyph]) -> Vec<Fragment> {
    use unicode_bidi::{BidiClass, BidiInfo, bidi_class};
    let mut pieces: Vec<(&str, Option<PdfRect>)> = Vec::new();
    let mut previous: Option<&Glyph> = None;
    for g in line {
        if let Some(prev) = previous {
            if g.x == prev.x && g.y == prev.y && g.text == prev.text {
                continue;
            }
            let shaped = prev.text.chars().chain(g.text.chars()).any(
                |c| matches!(c,'\u{900}'..='\u{dff}'|'\u{e00}'..='\u{eff}'|'\u{1780}'..='\u{17ff}'),
            );
            let word_gap = if shaped { 0.9 } else { 0.35 };
            if g.x - prev.end > g.size * word_gap && !prev.text.ends_with(' ') {
                pieces.push((" ", None));
            }
        }
        pieces.push((g.text.as_str(), Some(g.rect)));
        previous = Some(g);
    }
    if !pieces.iter().any(|(s, _)| {
        s.chars()
            .any(|c| matches!(bidi_class(c), BidiClass::R | BidiClass::AL))
    }) {
        return pieces
            .into_iter()
            .map(|(s, rect)| Fragment {
                text: s.to_owned(),
                rect,
            })
            .collect();
    }
    let labels: String = pieces
        .iter()
        .map(|(s, _)| s.chars().next().unwrap_or(' '))
        .collect();
    let info = BidiInfo::new(&labels, None);
    let levels: Vec<_> = labels.char_indices().map(|(i, _)| info.levels[i]).collect();
    BidiInfo::reorder_visual(&levels)
        .into_iter()
        .map(|i| Fragment {
            text: pieces[i].0.to_owned(),
            rect: pieces[i].1,
        })
        .collect()
}

fn append_trimmed_span(
    fragments: &[Fragment],
    raw: &mut String,
    raw_pieces: &mut Vec<TextPiece>,
) {
    let mut full = String::new();
    let mut local: Vec<TextPiece> = Vec::new();
    for f in fragments {
        let start = full.len();
        full.push_str(&f.text);
        let end = full.len();
        if let Some(rect) = f.rect
            && end > start
        {
            local.push(TextPiece {
                byte_start: start,
                byte_end: end,
                rect,
            });
        }
    }
    let trimmed = full.trim();
    if trimmed.is_empty() {
        return;
    }
    let lead = full.len() - full.trim_start().len();
    let tail_end = lead + trimmed.len();
    let base = raw.len();
    raw.push_str(trimmed);
    for p in local {
        let s = p.byte_start.max(lead);
        let e = p.byte_end.min(tail_end);
        if e > s {
            raw_pieces.push(TextPiece {
                byte_start: base + (s - lead),
                byte_end: base + (e - lead),
                rect: p.rect,
            });
        }
    }
}

fn reading_order_layout(mut glyphs: Vec<Glyph>) -> PageLayout {
    glyphs.sort_by(|a, b| b.y.total_cmp(&a.y));
    let mut rows = Vec::new();
    let mut rest = glyphs.as_mut_slice();
    while let Some(first) = rest.first() {
        let count = rest.partition_point(|g| first.y - g.y <= first.size * 0.28);
        let (line, remaining) = rest.split_at_mut(count.max(1));
        rest = remaining;
        line.sort_by(|a, b| a.x.total_cmp(&b.x));
        let spans: Vec<_> = line
            .chunk_by(|a, b| b.x - a.end < b.size * 2.1)
            .map(|part| Span {
                x: part[0].x,
                fragments: span_fragments(part),
            })
            .collect();
        rows.push(spans);
    }

    let mut raw = String::new();
    let mut raw_pieces = Vec::new();
    let mut first_line = true;
    let mut push_newline = |raw: &mut String| {
        if !first_line {
            raw.push('\n');
        }
        first_line = false;
    };

    let mut i = 0;
    while i < rows.len() {
        let row = &rows[i];
        if row.len() == 2 {
            let n = rows[i..]
                .iter()
                .take_while(|r| {
                    r.len() == 2
                        && (r[0].x - row[0].x).abs() < 18.
                        && (r[1].x - row[1].x).abs() < 18.
                })
                .count();
            if n >= 2 {
                for col in 0..2 {
                    for r in &rows[i..i + n] {
                        push_newline(&mut raw);
                        append_trimmed_span(&r[col].fragments, &mut raw, &mut raw_pieces);
                    }
                }
                i += n;
                continue;
            }
        }
        push_newline(&mut raw);
        for (idx, span) in row.iter().enumerate() {
            if idx > 0 {
                raw.push('\t');
            }
            append_trimmed_span(&span.fragments, &mut raw, &mut raw_pieces);
        }
        i += 1;
    }

    // Normalize ligatures and filter controls while tracking exact byte offsets.
    let mut normalized = String::with_capacity(raw.len());
    let mut offset_map = vec![0usize; raw.len() + 1];
    for (idx, c) in raw.char_indices() {
        offset_map[idx] = normalized.len();
        match c {
            '\u{ad}' => {}
            '\u{fb00}'..='\u{fb06}' => normalized.extend(std::iter::once(c).nfkd()),
            _ if !c.is_control() || matches!(c, '\t' | '\n') => normalized.push(c),
            _ => {}
        }
        let next_idx = idx + c.len_utf8();
        for slot in &mut offset_map[idx + 1..next_idx] {
            *slot = normalized.len();
        }
    }
    offset_map[raw.len()] = normalized.len();

    let trimmed = normalized.trim();
    let lead = normalized.len() - normalized.trim_start().len();
    let tail_end = lead + trimmed.len();
    let mut pieces = Vec::with_capacity(raw_pieces.len());
    for p in raw_pieces {
        let ns = offset_map[p.byte_start];
        let ne = offset_map[p.byte_end];
        let s = ns.max(lead);
        let e = ne.min(tail_end);
        if e > s {
            pieces.push(TextPiece {
                byte_start: s - lead,
                byte_end: e - lead,
                rect: p.rect,
            });
        }
    }
    PageLayout {
        text: trimmed.to_owned().into(),
        pieces,
    }
}
