use super::{GrayPage, MAX_TEXT, OcrError, check_active, error};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr::{self, NonNull},
    time::Instant,
};

// The subset of Tesseract 5.5.0's capi.h used for in-memory recognition.
#[repr(C)]
struct TessBaseApi {
    _opaque: [u8; 0],
}

#[repr(C)]
struct TessMonitor {
    _opaque: [u8; 0],
}

#[repr(i32)]
enum EngineMode {
    Legacy = 0,
    Lstm = 1,
}

const PSM_AUTO: c_int = 3;

unsafe extern "C" {
    fn TessBaseAPICreate() -> *mut TessBaseApi;
    fn TessBaseAPIDelete(engine: *mut TessBaseApi);
    fn TessBaseAPIGetLoadedLanguagesAsVector(engine: *const TessBaseApi) -> *mut *mut c_char;
    fn TessBaseAPISetImage(
        engine: *mut TessBaseApi,
        pixels: *const u8,
        width: c_int,
        height: c_int,
        bytes_per_pixel: c_int,
        stride: c_int,
    );
    fn TessBaseAPISetSourceResolution(engine: *mut TessBaseApi, dpi: c_int);
    fn TessBaseAPISetPageSegMode(engine: *mut TessBaseApi, mode: c_int);
    fn TessBaseAPIDetectOrientationScript(
        engine: *mut TessBaseApi,
        orientation: *mut c_int,
        orientation_confidence: *mut f32,
        script: *mut *const c_char,
        script_confidence: *mut f32,
    ) -> c_int;
    fn TessBaseAPIRecognize(engine: *mut TessBaseApi, monitor: *mut TessMonitor) -> c_int;
    fn TessBaseAPIGetUTF8Text(engine: *mut TessBaseApi) -> *mut c_char;
    fn TessDeleteText(text: *const c_char);
    fn TessDeleteTextArray(text: *mut *mut c_char);
    fn TessMonitorCreate() -> *mut TessMonitor;
    fn TessMonitorDelete(monitor: *mut TessMonitor);
    fn TessMonitorSetCancelFunc(
        monitor: *mut TessMonitor,
        cancel: unsafe extern "C" fn(*mut c_void, c_int) -> bool,
    );
    fn TessMonitorSetCancelThis(monitor: *mut TessMonitor, context: *mut c_void);
    fn TessMonitorSetDeadlineMSecs(monitor: *mut TessMonitor, millis: c_int);

    fn TessBaseAPIInitWithModelReader(
        engine: *mut TessBaseApi,
        model: *const c_char,
        mode: EngineMode,
        reader: unsafe extern "C" fn(*const c_char, *mut usize) -> *const c_char,
    ) -> c_int;
}

unsafe extern "C" fn read_bundled_model(name: *const c_char, length: *mut usize) -> *const c_char {
    // Tesseract lends a NUL-terminated model path and a writable length field.
    let Ok(name) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return ptr::null();
    };
    let name = name.replace('\\', "/");
    let path = name.strip_prefix("./").unwrap_or(&name);
    let Some(key) = path.strip_suffix(".traineddata") else {
        return ptr::null();
    };
    let bytes: Option<&'static [u8]> = include!(concat!(env!("OUT_DIR"), "/ocr_models.rs"));
    if let Some(bytes) = bytes {
        unsafe { length.write(bytes.len()) };
        bytes.as_ptr().cast()
    } else {
        ptr::null()
    }
}

struct Engine(NonNull<TessBaseApi>);

impl Engine {
    fn new(model: &CStr, mode: EngineMode) -> Option<Self> {
        // The opaque handle is owned by this guard even if initialization fails.
        let engine = Self(NonNull::new(unsafe { TessBaseAPICreate() })?);
        let status = unsafe {
            TessBaseAPIInitWithModelReader(
                engine.0.as_ptr(),
                model.as_ptr(),
                mode,
                read_bundled_model,
            )
        };
        (status == 0).then_some(engine)
    }

    fn has_languages(&self, model: &str) -> bool {
        let loaded = unsafe { TessBaseAPIGetLoadedLanguagesAsVector(self.0.as_ptr()) };
        if loaded.is_null() {
            return false;
        }
        // The returned array owns null-terminated strings and ends in a null pointer.
        let mut languages = Vec::new();
        let mut cursor = loaded;
        unsafe {
            while !(*cursor).is_null() {
                languages.push(CStr::from_ptr(*cursor));
                cursor = cursor.add(1);
            }
        }
        let found = model.split('+').all(|key| {
            languages
                .iter()
                .any(|lang| lang.to_bytes() == key.as_bytes())
        });
        unsafe { TessDeleteTextArray(loaded) };
        found
    }

    fn set_image(&mut self, page: &GrayPage<'_>) {
        // Tesseract copies the validated grayscale buffer into its own Pix.
        unsafe {
            TessBaseAPISetImage(
                self.0.as_ptr(),
                page.pixels.as_ptr(),
                page.width,
                page.height,
                1,
                page.width,
            );
            TessBaseAPISetSourceResolution(self.0.as_ptr(), page.dpi);
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe { TessBaseAPIDelete(self.0.as_ptr()) };
    }
}

struct Monitor(NonNull<TessMonitor>);

impl Drop for Monitor {
    fn drop(&mut self) {
        unsafe { TessMonitorDelete(self.0.as_ptr()) };
    }
}

struct Text(NonNull<c_char>);

impl Drop for Text {
    fn drop(&mut self) {
        unsafe { TessDeleteText(self.0.as_ptr()) };
    }
}

pub(super) fn page_script(page: &GrayPage<'_>) -> Option<String> {
    let mut engine = Engine::new(c"osd", EngineMode::Legacy)?;
    engine.set_image(page);
    let mut script = ptr::null();
    let mut confidence = 0.0;
    let detected = unsafe {
        TessBaseAPIDetectOrientationScript(
            engine.0.as_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut script,
            &mut confidence,
        )
    };
    if detected == 0 || script.is_null() {
        return None;
    }
    // In the pinned implementation, the name is borrowed from the engine's UNICHARSET.
    let name = unsafe { CStr::from_ptr(script) }.to_str().ok()?;
    if confidence < if name == "Han" { 0.2 } else { 1.0 } {
        return None;
    }
    Some(
        match name {
            "Hangul" => "Korean",
            "Katakana" | "Hiragana" => "Japanese",
            name => name,
        }
        .to_owned(),
    )
}

pub(super) fn recognize<F: Fn() -> bool>(
    page: &GrayPage<'_>,
    model: &str,
    deadline: Instant,
    cancelled: &F,
) -> Result<String, OcrError> {
    struct CancelBridge<'a, F> {
        check: &'a F,
        tripped: bool,
    }

    unsafe extern "C" fn check_cancel<F: Fn() -> bool>(context: *mut c_void, _: c_int) -> bool {
        // Recognize calls this synchronously while the bridge is alive.
        let bridge = unsafe { &mut *context.cast::<CancelBridge<'_, F>>() };
        bridge.tripped |= (bridge.check)();
        bridge.tripped
    }

    check_active(deadline, cancelled)?;
    let model_name = CString::new(model).expect("OCR model keys are from the bundled catalog");
    let mut engine = Engine::new(&model_name, EngineMode::Lstm)
        .ok_or_else(|| error("画像の読み取りに必要なデータを開けませんでした。"))?;
    if !engine.has_languages(model) {
        return Err(error("選択した言語の読み取りデータが見つかりません。"));
    }
    unsafe { TessBaseAPISetPageSegMode(engine.0.as_ptr(), PSM_AUTO) };
    engine.set_image(page);

    let mut bridge = CancelBridge {
        check: cancelled,
        tripped: false,
    };
    let monitor = Monitor(
        NonNull::new(unsafe { TessMonitorCreate() })
            .ok_or_else(|| error("画像の読み取りが完了しませんでした。"))?,
    );
    let remaining = check_active(deadline, cancelled)?;
    let recognized = unsafe {
        TessMonitorSetDeadlineMSecs(monitor.0.as_ptr(), remaining.as_millis().max(1) as c_int);
        TessMonitorSetCancelFunc(monitor.0.as_ptr(), check_cancel::<F>);
        TessMonitorSetCancelThis(monitor.0.as_ptr(), ptr::from_mut(&mut bridge).cast());
        TessBaseAPIRecognize(engine.0.as_ptr(), monitor.0.as_ptr())
    };
    if bridge.tripped {
        return Err(OcrError::Cancelled);
    }
    check_active(deadline, cancelled)?;
    if recognized != 0 {
        return Err(error("画像の読み取りが完了しませんでした。"));
    }
    let Some(text) = NonNull::new(unsafe { TessBaseAPIGetUTF8Text(engine.0.as_ptr()) }).map(Text)
    else {
        return Ok(String::new());
    };
    let text = unsafe { CStr::from_ptr(text.0.as_ptr()) }.to_bytes();
    if text.len() > MAX_TEXT {
        return Err(error("読み取った文字が多すぎます。"));
    }
    Ok(String::from_utf8_lossy(text).into_owned())
}
