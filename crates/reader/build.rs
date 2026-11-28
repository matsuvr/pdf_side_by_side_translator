#[cfg(target_os = "macos")]
fn main() {
    use std::{env, path::PathBuf, process::Command};
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.work/llama-install");
    let header = root.join("include/llama.h");
    assert!(
        header.is_file(),
        "Prepare the locked upstream with python3 scripts/prepare_llama.py"
    );
    let sdk = Command::new("xcrun")
        .arg("--show-sdk-path")
        .output()
        .expect("macOS SDK");
    bindgen::Builder::default()
        .header(header.to_str().unwrap()).clang_arg(format!("-I{}",root.join("include").display()))
        .clang_arg("-isysroot").clang_arg(String::from_utf8(sdk.stdout).unwrap().trim())
        .allowlist_function("llama_(backend_(init|free)|model_(default_params|load_from_file_ptr|free|get_vocab|n_ctx_train)|context_default_params|init_from_model|free|tokenize|token_to_piece|batch_get_one|decode|get_logits_ith|vocab_(n_tokens|is_control|is_eog)|log_set)")
        .allowlist_function("ggml_log_set")
        .layout_tests(false).generate_comments(false)
        .generate().expect("generate llama C bindings").write_to_file(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("llama.rs")).unwrap();
    println!("cargo:rerun-if-changed={}", root.join("include").display());
    println!("cargo:rerun-if-changed={}", root.join("lib").display());
    println!(
        "cargo:rustc-link-search=native={}",
        root.join("lib").display()
    );
    for lib in ["llama", "ggml", "ggml-cpu", "ggml-metal", "ggml-base"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    let clang = Command::new("xcrun")
        .args(["clang", "--print-resource-dir"])
        .output()
        .unwrap();
    println!(
        "cargo:rustc-link-search=native={}/lib/darwin",
        String::from_utf8(clang.stdout).unwrap().trim()
    );
    println!("cargo:rustc-link-lib=static=clang_rt.osx");
    for fw in ["Metal", "MetalKit", "Accelerate", "Foundation"] {
        println!("cargo:rustc-link-lib=framework={fw}");
    }
    println!("cargo:rustc-link-lib=c++");
}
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
#[cfg(not(any(windows, target_os = "macos")))]
fn main() {}
