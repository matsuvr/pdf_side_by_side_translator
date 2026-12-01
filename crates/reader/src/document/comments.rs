use super::{Document, PdfRect};
use hayro::{
    hayro_interpret::util::TransformExt,
    hayro_syntax::object::{self, Array, Dict, MaybeRef, Name, Object},
    kurbo::{Affine, Point, Rect},
};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct PdfComment {
    pub source: Arc<str>,
    /// Display-oriented PDF points. A zero-size rectangle denotes a point note.
    pub rects: Arc<[PdfRect]>,
}

impl Document {
    pub fn comments(&self, index: usize) -> Result<Vec<PdfComment>, String> {
        let page = self.page(index)?;
        let Some(annots) = page.raw().get::<Array>("Annots") else {
            return Ok(Vec::new());
        };
        let transform = page.initial_transform(true).to_kurbo();
        Ok(annots
            .raw_iter()
            .filter_map(|entry| {
                let dict = match entry {
                    MaybeRef::Ref(r) => page.xref().get::<Dict>(r.into())?,
                    MaybeRef::NotRef(Object::Dict(d)) => d,
                    _ => return None,
                };
                let kind = dict.get::<Name>("Subtype")?;
                // Popup windows, form widgets and link descriptions are not comments.
                if !matches!(
                    kind.as_str(),
                    "Text"
                        | "FreeText"
                        | "Line"
                        | "Square"
                        | "Circle"
                        | "Polygon"
                        | "PolyLine"
                        | "Highlight"
                        | "Underline"
                        | "Squiggly"
                        | "StrikeOut"
                        | "Stamp"
                        | "Caret"
                        | "Ink"
                        | "FileAttachment"
                        | "Sound"
                        | "Redact"
                ) {
                    return None;
                }
                let source = dict
                    .get::<object::String>("Contents")
                    .map(|s| decode_text(s.as_bytes()))
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| rich_text(&dict))?;
                let source = source.trim();
                if source.is_empty() {
                    return None;
                }
                // A reply can have its own sticky-note icon away from the passage it discusses.
                let parent = dict.get::<Dict>("IRT");
                let mut rects = parent
                    .as_ref()
                    .map(|p| anchors(p, transform))
                    .unwrap_or_default();
                if rects.is_empty() {
                    rects = anchors(&dict, transform);
                }
                Some(PdfComment {
                    source: source.into(),
                    rects: rects.into(),
                })
            })
            .collect())
    }
}

fn anchors(dict: &Dict<'_>, transform: Affine) -> Vec<PdfRect> {
    let mut rects = Vec::new();
    if let Some(quads) = dict.get::<Array>("QuadPoints") {
        let coords: Vec<_> = quads.iter::<f32>().collect();
        for quad in coords.chunks_exact(8) {
            if quad.iter().all(|n| n.is_finite()) {
                let mut points = quad
                    .chunks_exact(2)
                    .map(|xy| transform * Point::new(xy[0].into(), xy[1].into()));
                let first = points.next().unwrap();
                let bounds = points.fold(Rect::from_points(first, first), |r, p| r.union_pt(p));
                rects.push(PdfRect::from_bounds(
                    bounds.x0, bounds.y0, bounds.x1, bounds.y1,
                ));
            }
        }
    }
    if rects.is_empty()
        && let Some(r) = dict.get::<object::Rect>("Rect")
    {
        let bounds = transform.transform_rect_bbox(Rect::new(r.x0, r.y0, r.x1, r.y1));
        if bounds.is_finite() {
            let point = dict
                .get::<Name>("Subtype")
                .is_some_and(|n| n.as_str() == "Text");
            rects.push(if point {
                let p = bounds.center();
                PdfRect {
                    x: p.x,
                    y: p.y,
                    ..Default::default()
                }
            } else {
                PdfRect::from_bounds(bounds.x0, bounds.y0, bounds.x1, bounds.y1)
            });
        }
    }
    rects
}

fn decode_text(bytes: &[u8]) -> String {
    if let Some(s) = bytes.strip_prefix(&[0xfe, 0xff]) {
        char::decode_utf16(s.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])))
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect()
    } else if let Some(s) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        String::from_utf8_lossy(s).into_owned()
    } else {
        // PDFDocEncoding differs from Latin-1 in these three ranges (ISO 32000, Annex D).
        const ACCENTS: [char; 8] = ['˘', 'ˇ', 'ˆ', '˙', '˝', '˛', '˚', '˜'];
        const SPECIAL: [char; 32] = [
            '•', '†', '‡', '…', '—', '–', 'ƒ', '⁄', '‹', '›', '−', '‰', '„', '“', '”', '‘', '’',
            '‚', '™', 'ﬁ', 'ﬂ', 'Ł', 'Œ', 'Š', 'Ÿ', 'Ž', 'ı', 'ł', 'œ', 'š', 'ž', '�',
        ];
        bytes
            .iter()
            .map(|&b| match b {
                0x18..=0x1f => ACCENTS[usize::from(b - 0x18)],
                0x80..=0x9f => SPECIAL[usize::from(b - 0x80)],
                0xa0 => '€',
                0x7f | 0xad => char::REPLACEMENT_CHARACTER,
                _ => char::from(b),
            })
            .collect()
    }
}

fn rich_text(dict: &Dict<'_>) -> Option<String> {
    let xml = match dict.get::<Object>("RC")? {
        Object::String(s) => decode_text(s.as_bytes()),
        Object::Stream(s) => String::from_utf8(s.decoded().ok()?.into_owned()).ok()?,
        _ => return None,
    };
    let doc = roxmltree::Document::parse(&xml).ok()?;
    let mut text = String::new();
    for node in doc.descendants() {
        if node.is_text() {
            text.push_str(node.text().unwrap_or_default());
        } else if matches!(node.tag_name().name(), "p" | "br") && !text.ends_with('\n') {
            text.push('\n');
        }
    }
    Some(text)
}
