use crate::document::PageImage;
#[cfg(any(windows, target_os = "macos"))]
mod native;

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

#[cfg(any(windows, target_os = "macos"))]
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
        Err(OcrError::Message(
            "OCRはこの環境では利用できません。".into(),
        ))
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
