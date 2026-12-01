#[path = "../../../scripts/llama-build.rs"]
mod llama_build;
#[cfg(target_os = "macos")]
fn main() {
    llama_build::link();
}
#[cfg(not(target_os = "macos"))]
fn main() {}
