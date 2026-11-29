#[cfg(windows)]
fn main() {
    use std::{env, path::PathBuf, process::Command};

    let reader = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = reader.join("../..");
    let build = root.join("build/native/reader-ocr");
    let run = |command: &mut Command| {
        let status = command.status().expect("start OCR build command");
        assert!(status.success(), "OCR build failed: {command:?}");
    };
    run(Command::new("python").arg(root.join("scripts/bootstrap_image_reading.py")));
    run(Command::new("cmake")
        .arg("-S")
        .arg(reader.join("ocr"))
        .arg("-B")
        .arg(&build)
        .args(["-A", "x64"]));
    run(Command::new("cmake").arg("--build").arg(&build).args([
        "--config",
        "Release",
        "--parallel",
        "8",
        "--target",
        "pdf_ocr",
    ]));
    let bin = build.join("bin");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    std::fs::copy(bin.join("pdf_ocr.dll"), out.join("pdf_ocr.dll"))
        .expect("stage OCR DLL for Cargo tests");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-search=native={}", bin.display());
    println!("cargo:rustc-link-lib=dylib=pdf_ocr");
    for input in [
        "crates/reader/ocr",
        "scripts/bootstrap_image_reading.py",
        "scripts/common.py",
        "scripts/image_reading_assets.py",
        "deps/image_reading_languages.tsv",
        "deps/image_reading_models.tsv",
        "deps/patches/cld2-skip-empty-language-slots.patch",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(input).display());
    }
}
#[cfg(not(windows))]
fn main() {}
