use std::path::{Path, PathBuf};
#[cfg(not(target_os = "macos"))]
use std::{fs::File, io::Read};

pub const MODEL: &str = "plamo-3-translate-0.8b-Q4_K_M.gguf";

#[cfg(target_os = "macos")]
fn original_bundle_path(bundle: &Path) -> Option<PathBuf> {
    use core_foundation::{
        base::TCFType,
        error::CFErrorRef,
        url::{CFURL, CFURLRef},
    };

    // This read-only Security SPI has no public SDK header. Resolve it at runtime
    // so an unavailable symbol cannot prevent the viewer from starting.
    type OriginalPath = unsafe extern "C" fn(CFURLRef, *mut CFErrorRef) -> CFURLRef;
    let url = CFURL::from_path(bundle, true)?;
    unsafe {
        let security =
            libloading::Library::new("/System/Library/Frameworks/Security.framework/Security")
                .ok()?;
        let original = security
            .get::<OriginalPath>(b"SecTranslocateCreateOriginalPathForURL\0")
            .ok()?;
        let result = original(url.as_concrete_TypeRef(), std::ptr::null_mut());
        if result.is_null() {
            return None;
        }
        CFURL::wrap_under_create_rule(result).to_path()
    }
}

pub fn app_directory() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let directory = exe.parent().ok_or("アプリの場所を確認できません。")?;
    #[cfg(target_os = "macos")]
    if let Some(bundle) = directory
        .ancestors()
        .find(|p| p.extension().is_some_and(|ext| ext == "app"))
    {
        let original = original_bundle_path(bundle);
        if let Some(parent) = original.as_deref().unwrap_or(bundle).parent() {
            return Ok(parent.to_path_buf());
        }
    }
    Ok(directory.to_path_buf())
}

pub fn bundled_model() -> Result<PathBuf, String> {
    Ok(app_directory()?.join(MODEL))
}

pub fn has_bundled_model() -> bool {
    bundled_model().is_ok_and(|p| p.is_file())
}

#[derive(Clone, Debug)]
pub struct ModelInfo {
    pub backend: &'static str,
    pub context: u32,
    pub threads: u32,
    pub digest: [u8; 32],
}

#[cfg(not(target_os = "macos"))]
fn open_gguf(path: &Path) -> Result<(plamo3_translate_rs::Engine, ModelInfo), String> {
    profiling::scope!("Load GGUF");
    let file = File::open(path)
        .map_err(|_| format!("モデルファイルを開けません。アプリと同じフォルダーに {MODEL} を置くか、「モデル設定」から選択してください。"))?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    const MAX_GGUF: u64 = 4 * 1024 * 1024 * 1024;
    if len == 0 || len > MAX_GGUF {
        return Err("翻訳モデルのサイズが対応範囲外です。".into());
    }
    let size = usize::try_from(len).map_err(|_| "翻訳モデルのサイズが対応範囲外です。")?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size + 1)
        .map_err(|_| "モデル用のメモリを確保できません。")?;
    {
        profiling::scope!("Read GGUF");
        file.take(len + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
    }
    if bytes.len() != size {
        return Err("読み込み中にモデルファイルのサイズが変化しました。".into());
    }
    let digest: [u8; 32] = {
        profiling::scope!("Hash GGUF");
        // This identifies identical model contents in the in-memory translation cache.
        // Use a small pool so hashing does not occupy every core while the UI draws.
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        match rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
            Ok(pool) => pool.install(|| {
                *blake3::Hasher::new()
                    .update_rayon(&bytes)
                    .finalize()
                    .as_bytes()
            }),
            Err(_) => *blake3::hash(&bytes).as_bytes(),
        }
    };
    let threads = plamo3_translate_rs::recommended_threads();
    let engine = {
        profiling::scope!("Initialize PLaMo engine");
        plamo3_translate_rs::Engine::from_snapshot(bytes, threads).map_err(|e| e.to_string())?
    };
    let info = ModelInfo {
        backend: plamo3_translate_rs::backend_label(),
        context: engine.context() as u32,
        threads: engine.threads() as u32,
        digest,
    };
    Ok((engine, info))
}

#[cfg(not(target_os = "macos"))]
pub struct Translator {
    engine: plamo3_translate_rs::Engine,
    info: ModelInfo,
}

#[cfg(not(target_os = "macos"))]
impl Translator {
    pub fn open(path: &Path) -> Result<Self, String> {
        let (engine, info) = open_gguf(path)?;
        Ok(Self { engine, info })
    }
    pub fn info(&self) -> &ModelInfo {
        &self.info
    }
    pub fn translate(
        &self,
        source: &str,
        easy: bool,
        cancelled: impl Fn() -> bool,
        publish: impl FnMut(&str),
    ) -> Result<String, String> {
        self.engine
            .translate_page_stream(source, easy, cancelled, publish)
            .map_err(|e| e.to_string())
    }
}

#[cfg(target_os = "macos")]
#[path = "llama.rs"]
mod llama;
#[cfg(target_os = "macos")]
pub use llama::Translator;
