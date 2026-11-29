#[cfg(any(windows, target_os = "macos"))]
fn main() {
    use std::{env, path::PathBuf, process::Command};

    let reader = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = reader.join("../..");
    let build = root.join("build/native/reader-ocr");
    let run = |command: &mut Command| {
        let status = command.status().expect("start OCR build command");
        assert!(status.success(), "OCR build failed: {command:?}");
    };
    let python = if cfg!(windows) { "python" } else { "python3" };
    run(Command::new(python).arg(root.join("scripts/bootstrap_image_reading.py")));
    let mut configure = Command::new("cmake");
    configure
        .arg("-S")
        .arg(reader.join("ocr"))
        .arg("-B")
        .arg(&build);
    if cfg!(windows) {
        configure.args(["-A", "x64"]);
    } else {
        configure.args([
            "-DCMAKE_BUILD_TYPE=Release",
            "-DCMAKE_OSX_DEPLOYMENT_TARGET=14.0",
        ]);
    }
    run(&mut configure);
    let mut compile = Command::new("cmake");
    compile.arg("--build").arg(&build).args(["--parallel", "8", "--target", "pdf_ocr"]);
    if cfg!(windows) {
        compile.args(["--config", "Release"]);
    }
    run(&mut compile);
    let bin = build.join("bin");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let lib_name = if cfg!(windows) {
        "pdf_ocr.dll"
    } else {
        "libpdf_ocr.dylib"
    };
    std::fs::copy(bin.join(lib_name), out.join(lib_name))
        .expect("stage OCR library for Cargo tests");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-search=native={}", bin.display());
    println!("cargo:rustc-link-lib=dylib=pdf_ocr");
    if cfg!(target_os = "macos") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,@loader_path");
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", bin.display());
    }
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

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {}
