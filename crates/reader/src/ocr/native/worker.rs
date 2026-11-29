use super::{
    AUTO, FAILED, GrayPage, INVALID_SIZE, MAX_TEXT, OcrError, Reading, TIMEOUT, WorkerReply,
    check_active, decode_language, error, pixel_count, read_page,
};
use std::{
    ffi::c_int,
    io,
    time::{Duration, Instant},
};

#[cfg_attr(windows, path = "worker/windows.rs")]
#[cfg_attr(target_os = "macos", path = "worker/macos.rs")]
mod platform;

pub(super) use platform::{read, run};

const SWITCH: &str = "--internal-ocr-worker";
const POLL_INTERVAL: Duration = Duration::from_millis(20);

#[repr(C)]
#[derive(Clone, Copy)]
struct WorkerRequest {
    width: c_int,
    height: c_int,
    dpi: c_int,
    language: c_int,
}

impl WorkerRequest {
    fn new(page: &GrayPage<'_>, language: Option<usize>) -> Self {
        Self {
            width: page.width,
            height: page.height,
            dpi: page.dpi,
            language: language.map_or(AUTO, |index| index as c_int),
        }
    }

    fn pixel_count(self) -> Result<usize, OcrError> {
        pixel_count(self.width as usize, self.height as usize)
            .filter(|_| self.dpi > 0)
            .ok_or_else(|| error(INVALID_SIZE))
    }

    fn recognize(self, pixels: &[u8], deadline: Instant) -> Result<Reading, OcrError> {
        let page = GrayPage {
            pixels,
            width: self.width,
            height: self.height,
            dpi: self.dpi,
        };
        let reading = read_page(&page, decode_language(self.language)?, deadline, &|| false)?;
        reading.reply.text_len()?;
        Ok(reading)
    }
}

impl WorkerReply {
    fn text_len(self) -> Result<usize, OcrError> {
        let length = self.text_size as usize;
        if length > MAX_TEXT {
            return Err(error(FAILED));
        }
        Ok(length)
    }
}

fn os_error(operation: &str, err: io::Error) -> OcrError {
    OcrError::Message(format!("{operation}: {err}"))
}

fn wait_interval(deadline: Instant, cancelled: &impl Fn() -> bool) -> Result<Duration, OcrError> {
    Ok(check_active(deadline, cancelled)?.min(POLL_INTERVAL))
}

fn reading_from_worker(reply: WorkerReply, text: Vec<u8>) -> Reading {
    Reading {
        text: String::from_utf8_lossy(&text).into_owned(),
        reply,
    }
}
