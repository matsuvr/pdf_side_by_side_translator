use sha2::{Digest, Sha256};
#[cfg(windows)]
use std::io::Read;
use std::{
    fs::File,
    path::{Path, PathBuf},
};

pub const MODEL: &str = "plamo-3-translate-0.8b-Q4_K_M.gguf";

pub fn bundled_model() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let directory = exe.parent().ok_or("アプリの場所を確認できません。")?;
    #[cfg(target_os = "macos")]
    let directory = directory
        .ancestors()
        .find(|p| p.extension().is_some_and(|ext| ext == "app"))
        .and_then(Path::parent)
        .unwrap_or(directory);
    Ok(directory.join(MODEL))
}

#[cfg(windows)]
pub struct Translator(plamo3_translate_rs::Engine);

#[cfg(windows)]
impl Translator {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path)
            .map_err(|_| format!("アプリと同じフォルダーに {MODEL} を置いてください。"))?;
        let mut bytes = Vec::new();
        const SIZE: usize = 573_126_848;
        if file.metadata().map_err(|e| e.to_string())?.len() != SIZE as u64 {
            return Err("翻訳モデルのサイズが一致しません。".into());
        }
        bytes
            .try_reserve_exact(SIZE + 1)
            .map_err(|_| "モデル用のメモリを確保できません。")?;
        file.take(SIZE as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if format!("{:x}", Sha256::digest(&bytes))
            != "70891ec70dc7ab4205745a38307867c2881b99239f20327927633abfe4bc9ec6"
        {
            return Err("翻訳モデルが同梱版と一致しません。".into());
        }
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get().saturating_sub(1).clamp(1, 8));
        plamo3_translate_rs::Engine::from_snapshot(bytes, threads)
            .map(Self)
            .map_err(|e| e.to_string())
    }
    pub fn translate(
        &self,
        source: &str,
        easy: bool,
        cancelled: impl Fn() -> bool,
        publish: impl FnMut(&str),
    ) -> Result<String, String> {
        self.0
            .translate_page_stream(source, easy, cancelled, publish)
            .map_err(|e| e.to_string())
    }
}

#[cfg(target_os = "macos")]
#[path = "llama.rs"]
mod llama;
#[cfg(target_os = "macos")]
pub use llama::Translator;
