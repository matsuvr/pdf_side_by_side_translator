#[cfg(target_os = "macos")]
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

#[cfg(not(target_os = "macos"))]
pub const MODEL: &str = "plamo-3-translate-0.8b-Q4_K_M.gguf";
#[cfg(target_os = "macos")]
pub const MODEL: &str = plamo_metal_q4::MODEL_FILENAME;
#[cfg(target_os = "macos")]
const GGUF_MODEL: &str = "plamo-3-translate-0.8b-Q4_K_M.gguf";

pub fn app_directory() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let directory = exe.parent().ok_or("アプリの場所を確認できません。")?;
    #[cfg(target_os = "macos")]
    let directory = directory
        .ancestors()
        .find(|p| p.extension().is_some_and(|ext| ext == "app"))
        .and_then(Path::parent)
        .unwrap_or(directory);
    Ok(directory.to_path_buf())
}

pub fn bundled_model() -> Result<PathBuf, String> {
    let directory = app_directory()?;
    let primary = directory.join(MODEL);
    #[cfg(target_os = "macos")]
    if !primary.is_file() {
        let gguf = directory.join(GGUF_MODEL);
        if gguf.is_file() {
            return Ok(gguf);
        }
    }
    Ok(primary)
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
enum MacBackend {
    Metal(plamo_metal_q4::Engine),
    Cpu(plamo3_translate_rs::Engine),
}

#[cfg(target_os = "macos")]
pub struct Translator {
    backend: MacBackend,
    info: ModelInfo,
}

#[cfg(target_os = "macos")]
fn file_sha256(path: &Path) -> Result<[u8; 32], String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

#[cfg(target_os = "macos")]
impl Translator {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut magic = [0u8; 4];
        let is_gguf = File::open(path)
            .and_then(|mut f| f.read_exact(&mut magic))
            .is_ok()
            && &magic == b"GGUF";
        if is_gguf || path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf")) {
            let (engine, info) = open_gguf(path)?;
            return Ok(Self {
                backend: MacBackend::Cpu(engine),
                info,
            });
        }
        let engine = plamo_metal_q4::Engine::open(path).map_err(|e| {
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                format!("アプリと同じフォルダーに {MODEL} を置くか、「モデル設定」から選択してください。")
            } else {
                e.to_string()
            }
        })?;
        let digest = file_sha256(path)?;
        Ok(Self {
            backend: MacBackend::Metal(engine),
            info: ModelInfo {
                backend: "Metal",
                context: 32768,
                threads: 1,
                digest,
            },
        })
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
        match &self.backend {
            MacBackend::Metal(engine) => engine
                .translate_stream(source, easy, cancelled, publish)
                .map(|r| r.text)
                .map_err(|e| e.to_string()),
            MacBackend::Cpu(engine) => engine
                .translate_page_stream(source, easy, cancelled, publish)
                .map_err(|e| e.to_string()),
        }
    }
}
