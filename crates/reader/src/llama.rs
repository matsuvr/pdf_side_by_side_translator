use super::{MODEL, ModelInfo};
use sha2_model::{Digest, Sha256};
use std::{
    ffi::{c_char, c_void},
    fs::File,
    io::Read,
    path::Path,
    ptr::NonNull,
    sync::Once,
};

include!(concat!(env!("OUT_DIR"), "/pfn_model.rs"));

#[allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    dead_code
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/llama.rs"));
}

unsafe extern "C" fn quiet(_: sys::ggml_log_level, _: *const c_char, _: *mut c_void) {}
struct Context(NonNull<sys::llama_context>);
impl Drop for Context {
    fn drop(&mut self) {
        unsafe { sys::llama_free(self.0.as_ptr()) };
    }
}
struct Sampler(NonNull<sys::llama_sampler>);
impl Drop for Sampler {
    fn drop(&mut self) {
        unsafe { sys::llama_sampler_free(self.0.as_ptr()) };
    }
}
pub struct Translator {
    model: NonNull<sys::llama_model>,
    info: ModelInfo,
}
impl Drop for Translator {
    fn drop(&mut self) {
        unsafe {
            sys::llama_model_free(self.model.as_ptr());
        }
    }
}

impl Translator {
    pub fn open(path: &Path) -> Result<Self, String> {
        profiling::scope!("Load GGUF");
        let file = File::open(path).map_err(|e| format!(
            "モデルを開けません。アプリと同じフォルダーに {MODEL} を置くか、「モデル設定」から選択してください。{e}"
        ))?;
        let mismatch = "PFN公式のPLaMo 0.8B Q4_K_M GGUFと一致しません。";
        if file.metadata().map_err(|e| e.to_string())?.len() != MODEL_SIZE as u64 {
            return Err(mismatch.into());
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(MODEL_SIZE + 1)
            .map_err(|_| "モデル用のメモリを確保できません。")?;
        file.take(MODEL_SIZE as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        if bytes.len() != MODEL_SIZE || digest != MODEL_SHA256 {
            return Err(mismatch.into());
        }

        static INIT: Once = Once::new();
        INIT.call_once(|| unsafe {
            sys::ggml_log_set(Some(quiet), std::ptr::null_mut());
            sys::llama_log_set(Some(quiet), std::ptr::null_mut());
            sys::llama_backend_init();
        });
        if !unsafe { sys::llama_supports_gpu_offload() } {
            return Err("翻訳にはApple SiliconのMetal GPUが必要です。".into());
        }
        let mut params = unsafe { sys::llama_model_default_params() };
        params.n_gpu_layers = -1;
        params.load_mode = sys::llama_load_mode_LLAMA_LOAD_MODE_NONE;
        // The upstream loader synchronously copies tensors when mmap is disabled.
        // Pass the verified bytes so a concurrent file change cannot affect inference.
        let stream = NonNull::new(unsafe {
            libc::fmemopen(bytes.as_mut_ptr().cast(), bytes.len(), c"rb".as_ptr())
        })
        .ok_or("検証済みモデルを読み取れません。")?;
        let model = unsafe { sys::llama_model_load_from_file_ptr(stream.as_ptr().cast(), params) };
        unsafe { libc::fclose(stream.as_ptr()) };
        let model = NonNull::new(model).ok_or("Metalに翻訳モデルを読み込めません。")?;
        let info = ModelInfo {
            backend: "Metal",
            context: unsafe { sys::llama_model_n_ctx_train(model.as_ptr()) }.clamp(0, 32768) as u32,
            threads: unsafe { sys::llama_context_default_params() }
                .n_threads
                .max(1) as u32,
            digest,
        };
        Ok(Self { model, info })
    }

    pub fn info(&self) -> &ModelInfo {
        &self.info
    }

    fn tokenize(&self, text: &str) -> Result<Vec<i32>, String> {
        let vocab = unsafe { sys::llama_model_get_vocab(self.model.as_ptr()) };
        let mut tokens = vec![0; text.len() + 4];
        let n = unsafe {
            sys::llama_tokenize(
                vocab,
                text.as_ptr().cast(),
                text.len() as i32,
                tokens.as_mut_ptr(),
                tokens.len() as i32,
                false, // The official PFML3 prompt starts with an explicit BOS.
                true,
            )
        };
        if n < 0 {
            return Err("原文をトークンに変換できません。".into());
        }
        tokens.truncate(n as usize);
        Ok(tokens)
    }

    pub fn translate(
        &self,
        source: &str,
        easy: bool,
        cancelled: impl Fn() -> bool,
        mut publish: impl FnMut(&str),
    ) -> Result<String, String> {
        if cancelled() {
            return Err("cancelled".into());
        }
        let prompt = plamo3_translate_rs::TranslationRequest {
            text: source,
            target: if easy { "ja-easy" } else { "ja" },
            form: (!easy).then_some("plain"),
            ..Default::default()
        }
        .prompt()
        .map_err(|e| e.to_string())?;
        let mut tokens = self.tokenize(&prompt)?;
        let capacity = self.info.context as usize;
        if tokens.len() >= capacity {
            return Err("ページがモデルの入力上限を超えています。".into());
        }
        let limit = (tokens.len() * 2 + 128)
            .max(512)
            .min(capacity - tokens.len());
        let mut params = unsafe { sys::llama_context_default_params() };
        params.n_ctx = (tokens.len() + limit) as u32;
        let batch_size = params.n_batch.min(params.n_ctx) as usize;
        let ctx = Context(
            NonNull::new(unsafe { sys::llama_init_from_model(self.model.as_ptr(), params) })
                .ok_or("推論用のメモリを確保できません。")?,
        );
        let evaluate = |ids: &mut [i32]| {
            if cancelled() {
                return Err("cancelled");
            }
            let batch = unsafe { sys::llama_batch_get_one(ids.as_mut_ptr(), ids.len() as i32) };
            if unsafe { sys::llama_decode(ctx.0.as_ptr(), batch) } == 0 {
                Ok(())
            } else {
                Err("推論処理を続行できません。")
            }
        };
        for chunk in tokens.chunks_mut(batch_size) {
            evaluate(chunk)?;
        }
        let vocab = unsafe { sys::llama_model_get_vocab(self.model.as_ptr()) };
        let sampler = Sampler(
            NonNull::new(unsafe { sys::llama_sampler_init_greedy() })
                .ok_or("トークン選択器を初期化できません。")?,
        );
        let mut result = Vec::new();
        let mut piece = vec![0u8; 64];
        let mut valid = 0;
        for generated in 0..=limit {
            if cancelled() {
                return Err("cancelled".into());
            }
            let token =
                unsafe { sys::llama_sampler_sample(sampler.0.as_ptr(), ctx.0.as_ptr(), -1) };
            if unsafe { sys::llama_vocab_is_eog(vocab, token) } {
                return String::from_utf8(result).map_err(|e| e.to_string());
            }
            if generated == limit {
                break;
            }
            let get_piece = |buf: &mut [u8]| unsafe {
                sys::llama_token_to_piece(
                    vocab,
                    token,
                    buf.as_mut_ptr().cast(),
                    buf.len() as i32,
                    0,
                    false,
                )
            };
            let mut n = get_piece(&mut piece);
            if n < 0 {
                piece.resize(n.unsigned_abs() as usize, 0);
                n = get_piece(&mut piece);
            }
            let n = usize::try_from(n).map_err(|_| "訳文の文字を復号できません。")?;
            result.extend_from_slice(&piece[..n]);
            let tail = &result[valid..];
            let n = std::str::from_utf8(tail).map_or_else(|e| e.valid_up_to(), str::len);
            if n > 0 {
                publish(std::str::from_utf8(&tail[..n]).map_err(|e| e.to_string())?);
                valid += n;
            }
            evaluate(&mut [token])?;
        }
        Err("ページの翻訳が生成上限に達しました。".into())
    }
}
