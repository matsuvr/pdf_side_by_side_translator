mod engine;
mod metal;

pub use engine::{Engine, Translation};
pub const MODEL_FILENAME: &str = "plamo-3-translate-0.8b-Q4_K_M.gguf";
pub const MODEL_BYTES: usize = 573126848;
pub const MODEL_SHA256: &str = "70891ec70dc7ab4205745a38307867c2881b99239f20327927633abfe4bc9ec6";
