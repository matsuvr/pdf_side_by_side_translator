use crate::document::PageImage;
use std::{
    ffi::{CString, c_char, c_void},
    slice,
};

#[derive(Clone, Debug, Default)]
pub struct OcrOutcome {
    pub text: String,
    pub language: String,
    pub candidates: String,
    pub script_detected: bool,
}

#[derive(Debug)]
pub enum OcrError {
    Cancelled,
    Message(String),
}

fn rotate_grayscale(
    rgba: &[u8],
    width: usize,
    height: usize,
    rotation: u16,
) -> (Vec<u8>, usize, usize) {
    let gray_at = |x: usize, y: usize| -> u8 {
        let i = (y * width + x) * 4;
        ((u16::from(rgba[i]) * 77 + u16::from(rgba[i + 1]) * 150 + u16::from(rgba[i + 2]) * 29)
            >> 8) as u8
    };
    match rotation % 360 {
        90 => {
            let (nw, nh) = (height, width);
            let mut out = vec![0u8; nw * nh];
            for y in 0..height {
                for x in 0..width {
                    out[x * nw + (height - 1 - y)] = gray_at(x, y);
                }
            }
            (out, nw, nh)
        }
        180 => {
            let mut out = vec![0u8; width * height];
            for y in 0..height {
                for x in 0..width {
                    out[(height - 1 - y) * width + (width - 1 - x)] = gray_at(x, y);
                }
            }
            (out, width, height)
        }
        270 => {
            let (nw, nh) = (height, width);
            let mut out = vec![0u8; nw * nh];
            for y in 0..height {
                for x in 0..width {
                    out[(width - 1 - x) * nw + y] = gray_at(x, y);
                }
            }
            (out, nw, nh)
        }
        _ => {
            let out = rgba
                .chunks_exact(4)
                .map(|pixel| {
                    ((u16::from(pixel[0]) * 77
                        + u16::from(pixel[1]) * 150
                        + u16::from(pixel[2]) * 29)
                        >> 8) as u8
                })
                .collect();
            (out, width, height)
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
mod native {
    use super::*;

    type ReceiveOcr = unsafe extern "C" fn(
        *mut c_void,
        *const u8,
        usize,
        *const u8,
        usize,
        *const u8,
        usize,
        i32,
    );
    type CancelCheck = unsafe extern "C" fn(*mut c_void) -> i32;
    type ReceiveLanguage =
        unsafe extern "C" fn(*mut c_void, *const u8, usize, *const u8, usize);

    unsafe extern "C" {
        fn pdf_ocr_read(
            pixels: *const u8,
            length: usize,
            width: i32,
            height: i32,
            dpi: i32,
            language: *const u8,
            language_length: usize,
            use_worker: i32,
            cancelled: Option<CancelCheck>,
            cancel_context: *mut c_void,
            receive: ReceiveOcr,
            context: *mut c_void,
        ) -> i32;
        fn pdf_ocr_run_worker(argument: *const c_char) -> i32;
        fn pdf_ocr_languages(receive: ReceiveLanguage, context: *mut c_void);
    }

    unsafe extern "C" fn receive_ocr(
        context: *mut c_void,
        text: *const u8,
        text_length: usize,
        tag: *const u8,
        tag_length: usize,
        candidates: *const u8,
        candidates_length: usize,
        script_detected: i32,
    ) {
        let output = unsafe { &mut *context.cast::<OcrOutcome>() };
        let text = if text.is_null() || text_length == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(text, text_length) }
        };
        let tag = if tag.is_null() || tag_length == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(tag, tag_length) }
        };
        let candidates = if candidates.is_null() || candidates_length == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(candidates, candidates_length) }
        };
        *output = OcrOutcome {
            text: String::from_utf8_lossy(text).into_owned(),
            language: String::from_utf8_lossy(tag).into_owned(),
            candidates: String::from_utf8_lossy(candidates).into_owned(),
            script_detected: script_detected != 0,
        };
    }

    unsafe extern "C" fn check_cancel<F: Fn() -> bool>(context: *mut c_void) -> i32 {
        let f = unsafe { &*context.cast::<F>() };
        i32::from(f())
    }

    pub fn recognize<F: Fn() -> bool>(
        image: &PageImage,
        language: &str,
        rotation: u16,
        use_worker: bool,
        cancelled: F,
    ) -> Result<OcrOutcome, OcrError> {
        let (grayscale, width, height) =
            rotate_grayscale(&image.rgba, image.width as usize, image.height as usize, rotation);
        let page_w = if rotation % 180 != 0 {
            image.size.1
        } else {
            image.size.0
        };
        let dpi = (width as f64 * 72.0 / page_w.max(1.0)).round() as i32;
        let mut output = OcrOutcome::default();
        let status = unsafe {
            pdf_ocr_read(
                grayscale.as_ptr(),
                grayscale.len(),
                width as i32,
                height as i32,
                dpi.max(1),
                language.as_ptr(),
                language.len(),
                i32::from(use_worker),
                Some(check_cancel::<F>),
                (&cancelled as *const F as *mut F).cast(),
                receive_ocr,
                (&mut output as *mut OcrOutcome).cast(),
            )
        };
        match status {
            1 => Ok(output),
            2 => Err(OcrError::Cancelled),
            _ if !output.text.is_empty() => Err(OcrError::Message(output.text)),
            _ => Err(OcrError::Message(
                "このページの画像から文字を読み取れませんでした。".into(),
            )),
        }
    }

    pub fn run_worker(argument: &str) -> i32 {
        match CString::new(argument) {
            Ok(arg) => unsafe { pdf_ocr_run_worker(arg.as_ptr()) },
            Err(_) => 1,
        }
    }

    pub fn languages_tsv() -> String {
        unsafe extern "C" fn receive_lang(
            context: *mut c_void,
            tag: *const u8,
            tag_len: usize,
            label: *const u8,
            label_len: usize,
        ) {
            let out = unsafe { &mut *context.cast::<String>() };
            let tag = unsafe { slice::from_raw_parts(tag, tag_len) };
            let label = unsafe { slice::from_raw_parts(label, label_len) };
            out.push_str(&String::from_utf8_lossy(tag));
            out.push('\t');
            out.push_str(&String::from_utf8_lossy(label));
            out.push('\n');
        }
        let mut out = String::new();
        unsafe { pdf_ocr_languages(receive_lang, (&mut out as *mut String).cast()) };
        out
    }
}

pub fn recognize(
    image: &PageImage,
    language: &str,
    rotation: u16,
    use_worker: bool,
    cancelled: impl Fn() -> bool,
) -> Result<OcrOutcome, OcrError> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        native::recognize(image, language, rotation, use_worker, cancelled)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (image, language, rotation, use_worker, cancelled);
        Err(OcrError::Message("OCRはこの環境では利用できません。".into()))
    }
}

pub fn run_worker(argument: &str) -> i32 {
    #[cfg(any(windows, target_os = "macos"))]
    {
        native::run_worker(argument)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = argument;
        1
    }
}

pub fn languages_tsv() -> String {
    #[cfg(any(windows, target_os = "macos"))]
    {
        native::languages_tsv()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        String::new()
    }
}
