mod tesseract;
mod worker;

use super::{OcrError, OcrOutcome, PageImage, rotate_grayscale};
use std::{
    ffi::{CStr, c_char, c_int},
    sync::OnceLock,
    time::{Duration, Instant},
};

const MAX_SIDE: usize = 4096;
const MAX_AREA: usize = 8 * 1024 * 1024;
const MAX_TEXT: usize = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
const AUTO: c_int = -1;
const FAILED: &str = "このページの画像から文字を読み取れませんでした。";
const INVALID_SIZE: &str = "画像の寸法が上限を超えています。";
const UNSUPPORTED: &str = "画像の読み取りに対応していない言語です。";

struct GrayPage<'a> {
    pixels: &'a [u8],
    width: c_int,
    height: c_int,
    dpi: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct WorkerReply {
    language: c_int,
    alternatives: [c_int; 4],
    text_size: u32,
}

unsafe extern "C" {
    fn CLD2_DetectChecked(
        text: *const c_char,
        size: c_int,
        languages: *mut c_int,
        shares: *mut c_int,
        count: *mut c_int,
        reliable: *mut bool,
    ) -> c_int;
    fn CLD2_Tag(language: c_int) -> *const c_char;

}

struct Language {
    tag: &'static str,
    model: &'static str,
    label: &'static str,
    scripts: &'static str,
}

fn catalog() -> &'static [Language] {
    const TSV: &str = include_str!("../../../../deps/image_reading_languages.tsv");
    static LANGUAGES: OnceLock<Vec<Language>> = OnceLock::new();
    LANGUAGES.get_or_init(|| {
        TSV.lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
            .map(|line| {
                let mut fields = line.split('\t');
                Language {
                    tag: fields.next().expect("OCR language tag"),
                    model: fields.next().expect("OCR language model"),
                    label: fields.next().expect("OCR language label"),
                    scripts: fields.next().expect("OCR language scripts"),
                }
            })
            .collect()
    })
}

fn language_index(tag: &str) -> Option<usize> {
    catalog().iter().position(|language| language.tag == tag)
}

fn decode_language(index: c_int) -> Result<Option<usize>, OcrError> {
    match index {
        AUTO => Ok(None),
        index if (0..catalog().len() as c_int).contains(&index) => Ok(Some(index as usize)),
        _ => Err(error(UNSUPPORTED)),
    }
}

pub(super) fn languages_tsv() -> String {
    let mut tsv = String::new();
    for lang in catalog() {
        tsv.push_str(lang.tag);
        tsv.push('\t');
        tsv.push_str(lang.label);
        tsv.push('\n');
    }
    tsv
}

fn error(message: &str) -> OcrError {
    OcrError::Message(message.into())
}

fn check_active(deadline: Instant, cancelled: &impl Fn() -> bool) -> Result<Duration, OcrError> {
    if cancelled() {
        return Err(OcrError::Cancelled);
    }
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| error("画像の読み取りが時間上限に達しました。"))
}

fn pixel_count(width: usize, height: usize) -> Option<usize> {
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
        return None;
    }
    let count = width * height;
    (count <= MAX_AREA).then_some(count)
}

fn exact_model(language: usize) -> String {
    let language = &catalog()[language];
    if language.scripts == "Han" {
        format!("{}+eng", language.model)
    } else {
        language.model.to_owned()
    }
}

fn matches_script(language: &Language, script: &str) -> bool {
    language.scripts.split('+').any(|name| name == script)
}

fn detector_language(language: c_int, script: &str) -> Option<usize> {
    // Only pass a code returned by CLD2. Its tag is a static, NUL-terminated string.
    let tag = unsafe { CStr::from_ptr(CLD2_Tag(language)) }
        .to_str()
        .ok()?;
    let tag = match tag {
        "zh" | "zh-Hans" | "zh-CN" => "zh-hans",
        "zh-Hant" | "zh-TW" => "zh-hant",
        "jw" => "jv",
        "iw" => "he",
        "in" => "id",
        tag => tag,
    };
    language_index(tag).filter(|&i| matches_script(&catalog()[i], script))
}

#[derive(Default)]
struct Detection {
    language: Option<usize>,
    ranked: [Option<usize>; 3],
}

fn detect_languages(text: &str, script: &str) -> Detection {
    if text.len() < 64 {
        return Detection::default();
    }
    let mut languages = [0; 3];
    let mut shares = [0; 3];
    let mut count = 0;
    let mut reliable = false;
    let primary = unsafe {
        CLD2_DetectChecked(
            text.as_ptr().cast(),
            text.len() as c_int,
            languages.as_mut_ptr(),
            shares.as_mut_ptr(),
            &mut count,
            &mut reliable,
        )
    };
    Detection {
        language: if reliable && shares[0] >= 75 && count >= 40 {
            detector_language(primary, script)
        } else {
            None
        },
        ranked: std::array::from_fn(|i| {
            if shares[i] > 0 {
                detector_language(languages[i], script)
            } else {
                None
            }
        }),
    }
}

struct Reading {
    text: String,
    reply: WorkerReply,
}

impl Reading {
    fn new(text: String, language: Option<usize>, scripts: &str, detection: Detection) -> Self {
        const FAMILIES: &[&[&str]] = &[
            &["de", "en", "nl"],
            &["fr", "it", "es", "ca"],
            &["be", "ru", "bg", "sr"],
            &["sk", "pl", "hr", "sl", "sr"],
            &["lt", "lv"],
            &["ms", "id", "jv", "tl", "ceb"],
            &["az", "kk", "uz"],
        ];
        let same_script = |candidate: usize| {
            scripts
                .split('+')
                .any(|script| matches_script(&catalog()[candidate], script))
        };
        let mut alternatives = [AUTO; 4];
        let mut add = |candidate: usize| {
            let index = candidate as c_int;
            if Some(candidate) != language
                && !alternatives.contains(&index)
                && let Some(slot) = alternatives.iter_mut().find(|slot| **slot == AUTO)
            {
                *slot = index;
            }
        };
        for candidate in detection.ranked.into_iter().flatten() {
            add(candidate);
        }
        if let Some(language) = language {
            for family in FAMILIES
                .iter()
                .filter(|family| family.contains(&catalog()[language].tag))
            {
                for candidate in family
                    .iter()
                    .filter_map(|tag| language_index(tag))
                    .filter(|&i| same_script(i))
                {
                    add(candidate);
                }
            }
        }
        for candidate in (0..catalog().len()).filter(|&i| same_script(i)) {
            add(candidate);
        }
        Self {
            reply: WorkerReply {
                language: language.map_or(AUTO, |index| index as c_int),
                alternatives,
                text_size: text.len() as u32,
            },
            text,
        }
    }

    fn into_outcome(self) -> Result<OcrOutcome, OcrError> {
        let language = decode_language(self.reply.language)?;
        let mut candidates = Vec::new();
        for index in self.reply.alternatives {
            if let Some(index) = decode_language(index)? {
                candidates.push(catalog()[index].tag);
            }
        }
        Ok(OcrOutcome {
            text: self.text,
            language: language.map_or("und", |index| catalog()[index].tag).into(),
            candidates: candidates.join(","),
            script_detected: true,
        })
    }
}

fn read_page(
    page: &GrayPage<'_>,
    language: Option<usize>,
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<Reading, OcrError> {
    let read_exact = |language, detection| {
        let text = tesseract::recognize(page, &exact_model(language), deadline, cancelled)?;
        Ok(Reading::new(
            text,
            Some(language),
            catalog()[language].scripts,
            detection,
        ))
    };
    check_active(deadline, cancelled)?;
    if let Some(language) = language {
        return read_exact(language, Detection::default());
    }

    let script = tesseract::page_script(page);
    if let Some(script) = &script {
        let mut matches = (0..catalog().len()).filter(|&i| matches_script(&catalog()[i], script));
        if let (Some(language), None) = (matches.next(), matches.next()) {
            return read_exact(language, Detection::default());
        }
    }

    // The first pass reads the script. Only reliable guesses get a language-specific pass.
    const SCRIPT_MODELS: &[(&str, &str)] = &[
        ("Latin", "script/Latin"),
        ("Cyrillic", "script/Cyrillic"),
        ("Arabic", "script/Arabic"),
        ("Devanagari", "script/Devanagari"),
        ("Han", "chi_sim+chi_tra"),
    ];
    let (reader_script, model) = SCRIPT_MODELS
        .iter()
        .copied()
        .find(|(name, _)| Some(*name) == script.as_deref())
        .unwrap_or(SCRIPT_MODELS[0]);
    let text = tesseract::recognize(page, model, deadline, cancelled)?;
    let detected = detect_languages(&text, reader_script);
    if let Some(language) = detected.language
        && script.as_deref().is_none_or(|name| name == reader_script)
    {
        return read_exact(language, detected);
    }
    Ok(Reading::new(text, None, reader_script, detected))
}

pub(super) fn recognize(
    image: &PageImage,
    language: &str,
    rotation: u16,
    use_worker: bool,
    cancelled: impl Fn() -> bool,
) -> Result<OcrOutcome, OcrError> {
    profiling::scope!("OCR recognize page");
    if cancelled() {
        return Err(OcrError::Cancelled);
    }
    let language = if language.is_empty() {
        None
    } else {
        Some(language_index(language).ok_or_else(|| error(UNSUPPORTED))?)
    };
    let (width, height) = (image.width as usize, image.height as usize);
    let count = pixel_count(width, height).ok_or_else(|| error(INVALID_SIZE))?;
    if image.rgba.len() != count * 4 {
        return Err(error(INVALID_SIZE));
    }
    let (grayscale, width, height) = {
        profiling::scope!("OCR grayscale and rotate");
        rotate_grayscale(&image.rgba, width, height, rotation)
    };
    let page_width = if rotation % 180 != 0 {
        image.size.1
    } else {
        image.size.0
    };
    let dpi = (width as f64 * 72.0 / page_width.max(1.0)).round() as c_int;
    let page = GrayPage {
        pixels: &grayscale,
        width: width as c_int,
        height: height as c_int,
        dpi: dpi.max(1),
    };
    let reading = if use_worker {
        worker::read(&page, language, &cancelled)?
    } else {
        read_page(&page, language, Instant::now() + TIMEOUT, &cancelled)?
    };
    reading.into_outcome()
}

pub(super) fn run_worker(argument: &str) -> i32 {
    i32::from(worker::run(argument).is_err())
}
