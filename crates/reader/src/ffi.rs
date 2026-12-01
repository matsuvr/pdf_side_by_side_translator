use crate::{
    document::PdfRect,
    engine, ocr,
    session::{PagePosition, Reader, View},
};
use std::{
    ffi::{CStr, c_char},
    ptr,
};

#[repr(C)]
pub struct Bytes {
    data: *const u8,
    len: usize,
}
impl From<&[u8]> for Bytes {
    fn from(s: &[u8]) -> Self {
        Self {
            data: s.as_ptr(),
            len: s.len(),
        }
    }
}

#[repr(C)]
pub struct Rects {
    data: *const PdfRect,
    len: usize,
}
impl From<&[PdfRect]> for Rects {
    fn from(s: &[PdfRect]) -> Self {
        Self {
            data: s.as_ptr(),
            len: s.len(),
        }
    }
}

pub struct OwnedString(String);
pub struct OwnedRects(Vec<PdfRect>);

#[repr(C)]
pub struct ReaderView {
    revision: u64,
    image_id: u64,
    tile_id: u64,
    search_hit_id: u64,
    page: u32,
    count: u32,
    phase: u32,
    ocr_flags: u32,
    source: Bytes,
    translation: Bytes,
    message: Bytes,
    png: Bytes,
    tile_png: Bytes,
    page_width: f64,
    page_height: f64,
    tile_rect: PdfRect,
    ocr_language: Bytes,
    ocr_candidates: Bytes,
    search_rects: Rects,
}

unsafe fn utf8<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        None
    } else {
        unsafe { CStr::from_ptr(p) }.to_str().ok()
    }
}

fn box_string(s: String, out: *mut Bytes) -> *mut OwnedString {
    let boxed = Box::new(OwnedString(s));
    if let Some(out) = unsafe { out.as_mut() } {
        *out = boxed.0.as_bytes().into();
    }
    Box::into_raw(boxed)
}

#[unsafe(no_mangle)]
pub extern "C" fn reader_new() -> *mut Reader {
    engine::bundled_model()
        .ok()
        .and_then(|path| Reader::new(path).ok())
        .map_or(ptr::null_mut(), |s| Box::into_raw(Box::new(s)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_free(p: *mut Reader) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p) });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_use_ocr_worker(p: *const Reader, enabled: u32) {
    if let Some(r) = unsafe { p.as_ref() } {
        r.set_use_ocr_worker(enabled != 0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_run_ocr_worker(argument: *const c_char) -> i32 {
    match unsafe { utf8(argument) } {
        Some(arg) => ocr::run_worker(arg),
        None => 1,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn reader_has_bundled_model() -> u32 {
    u32::from(engine::has_bundled_model())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_bundled_model_path(out: *mut Bytes) -> *mut OwnedString {
    let path = engine::bundled_model()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    box_string(path, out)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_ocr_languages(out: *mut Bytes) -> *mut OwnedString {
    box_string(ocr::languages_tsv(), out)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_diagnostics(
    p: *const Reader,
    platform: *const c_char,
    out: *mut Bytes,
) -> *mut OwnedString {
    let text = match unsafe { p.as_ref() } {
        Some(r) => r.diagnostics(unsafe { utf8(platform) }.unwrap_or("")),
        None => String::new(),
    };
    box_string(text, out)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_string_free(p: *mut OwnedString) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p) });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_open(
    p: *const Reader,
    path: *const c_char,
    password: *const c_char,
) {
    if let (Some(r), Some(path)) = (unsafe { p.as_ref() }, unsafe { utf8(path) }) {
        r.open(path.into(), unsafe { utf8(password) }.unwrap_or("").into());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_close(p: *const Reader) {
    if let Some(r) = unsafe { p.as_ref() } {
        r.close();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_image_reading(p: *const Reader, enabled: u32) {
    if let Some(r) = unsafe { p.as_ref() } {
        r.image_reading(enabled != 0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_ocr_language(p: *const Reader, language: *const c_char) {
    if let (Some(r), Some(language)) = (unsafe { p.as_ref() }, unsafe { utf8(language) }) {
        r.ocr_language(language);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_rotation(p: *const Reader, degrees: i32) {
    if let Some(r) = unsafe { p.as_ref() } {
        r.rotation(degrees);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_request_tile(
    p: *const Reader,
    scale: f64,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) {
    if let Some(r) = unsafe { p.as_ref() } {
        r.request_tile(scale, x, y, width, height);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_page(p: *const Reader, page: u32) {
    if let Some(r) = unsafe { p.as_ref() } {
        r.page(page);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_find(p: *const Reader, query: *const c_char) {
    if let (Some(r), Some(q)) = (unsafe { p.as_ref() }, unsafe { utf8(query) }) {
        r.find(q.into());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_find_matching(
    p: *const Reader,
    query: *const c_char,
    backwards: u32,
    match_case: u32,
) {
    if let (Some(r), Some(q)) = (unsafe { p.as_ref() }, unsafe { utf8(query) }) {
        r.find_matching(q.into(), backwards != 0, match_case != 0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_cancel_find(p: *const Reader) {
    if let Some(r) = unsafe { p.as_ref() } {
        r.cancel_find();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_translation_options(p: *const Reader, automatic: u32, easy: u32) {
    if let Some(r) = unsafe { p.as_ref() } {
        r.translation_options(automatic != 0, easy != 0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_model(p: *const Reader, path: *const c_char) {
    if let (Some(r), Some(path)) = (unsafe { p.as_ref() }, unsafe { utf8(path) }) {
        r.select_model(path.into());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_hit_test(
    p: *const Reader,
    x: f64,
    y: f64,
    require_near: u32,
    out_offset: *mut usize,
) -> u32 {
    let Some(r) = (unsafe { p.as_ref() }) else {
        return 0;
    };
    match r.hit_test(x, y, require_near != 0) {
        Some(offset) => {
            if let Some(out) = unsafe { out_offset.as_mut() } {
                *out = offset;
            }
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_selection_rects(
    p: *const Reader,
    start: usize,
    end: usize,
    out: *mut Rects,
) -> *mut OwnedRects {
    let rects = match unsafe { p.as_ref() } {
        Some(r) => r.selection_rects(start, end),
        None => Vec::new(),
    };
    let boxed = Box::new(OwnedRects(rects));
    if let Some(out) = unsafe { out.as_mut() } {
        *out = boxed.0.as_slice().into();
    }
    Box::into_raw(boxed)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_rect_list_free(p: *mut OwnedRects) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p) });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_selection_text(
    p: *const Reader,
    start: usize,
    end: usize,
    out: *mut Bytes,
) -> *mut OwnedString {
    let text = match unsafe { p.as_ref() } {
        Some(r) => r.selection_text(start, end),
        None => String::new(),
    };
    box_string(text, out)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_save_position(
    p: *const Reader,
    page: u32,
    pdf_x: f64,
    pdf_y: f64,
    has_pdf: u32,
    text_offset: f64,
    has_text: u32,
) {
    if let Some(r) = unsafe { p.as_ref() } {
        r.save_position(
            page,
            PagePosition {
                pdf_x,
                pdf_y,
                has_pdf_anchor: has_pdf != 0,
                text_offset,
                has_text_anchor: has_text != 0,
            },
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_get_position(
    p: *const Reader,
    page: u32,
    pdf_x: *mut f64,
    pdf_y: *mut f64,
    has_pdf: *mut u32,
    text_offset: *mut f64,
    has_text: *mut u32,
) -> u32 {
    let Some(r) = (unsafe { p.as_ref() }) else {
        return 0;
    };
    let Some(pos) = r.get_position(page) else {
        return 0;
    };
    if let Some(o) = unsafe { pdf_x.as_mut() } {
        *o = pos.pdf_x;
    }
    if let Some(o) = unsafe { pdf_y.as_mut() } {
        *o = pos.pdf_y;
    }
    if let Some(o) = unsafe { has_pdf.as_mut() } {
        *o = u32::from(pos.has_pdf_anchor);
    }
    if let Some(o) = unsafe { text_offset.as_mut() } {
        *o = pos.text_offset;
    }
    if let Some(o) = unsafe { has_text.as_mut() } {
        *o = u32::from(pos.has_text_anchor);
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_poll(
    p: *const Reader,
    revision: u64,
    image: u64,
    tile: u64,
    out: *mut ReaderView,
) -> *mut View {
    let (Some(r), Some(out)) = (unsafe { p.as_ref() }, unsafe { out.as_mut() }) else {
        return ptr::null_mut();
    };
    let Some(view) = r.view(revision) else {
        return ptr::null_mut();
    };
    let mut ocr_flags = 0u32;
    if view.ocr_enabled {
        ocr_flags |= 1;
    }
    if view.ocr_script_detected {
        ocr_flags |= 2;
    }
    if view.ocr_pending_language {
        ocr_flags |= 4;
    }
    *out = ReaderView {
        revision: view.revision,
        image_id: view.image_id,
        tile_id: view.tile_id,
        search_hit_id: view.search_hit_id,
        page: view.page,
        count: view.count,
        phase: view.phase as u32,
        ocr_flags,
        source: view.source.as_bytes().into(),
        translation: view.translation.as_bytes().into(),
        message: view.message.as_bytes().into(),
        png: if image == view.image_id {
            Bytes::from(&[][..])
        } else {
            view.png.as_ref().into()
        },
        tile_png: if tile == view.tile_id {
            Bytes::from(&[][..])
        } else {
            view.tile_png.as_ref().into()
        },
        page_width: view.page_size.0,
        page_height: view.page_size.1,
        tile_rect: view.tile_rect,
        ocr_language: view.ocr_language.as_bytes().into(),
        ocr_candidates: view.ocr_candidates.as_bytes().into(),
        search_rects: view.search_rects.as_ref().into(),
    };
    Box::into_raw(Box::new(view))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_snapshot_comment(
    p: *const View,
    index: usize,
    out: *mut ReaderComment,
) -> u32 {
    let (Some(row), Some(out)) = (
        unsafe { p.as_ref() }.and_then(|v| v.comments.get(index)),
        unsafe { out.as_mut() },
    ) else {
        return 0;
    };
    *out = ReaderComment {
        source: row.original.source.as_bytes().into(),
        translated_label: row.translated_label().as_bytes().into(),
        rects: row.original.rects.as_ref().into(),
        phase: row.phase as u32,
    };
    1
}

#[repr(C)]
pub struct ReaderComment {
    source: Bytes,
    translated_label: Bytes,
    rects: Rects,
    phase: u32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_snapshot_free(p: *mut View) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p) });
    }
}
