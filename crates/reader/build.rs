#[cfg(target_os = "macos")]
#[path = "../../scripts/llama-build.rs"]
mod llama_build;

#[cfg(any(windows, target_os = "macos"))]
fn main() {
    use std::{env, fmt::Write, fs, path::PathBuf, process::Command};

    let reader = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = reader.join("../..");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    #[cfg(target_os = "macos")]
    {
        llama_build::link();
        let manifest = root.join("deps/models.json");
        let catalog: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        let model = &catalog["macos"];
        let hex = model["sha256"].as_str().unwrap();
        assert_eq!(hex.len(), 64);
        let digest: [u8; 32] =
            std::array::from_fn(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap());
        let size = model["bytes"].as_u64().unwrap();
        fs::write(
            out.join("pfn_model.rs"),
            format!(
                "const MODEL_SHA256: [u8; 32] = {digest:?};\nconst MODEL_SIZE: usize = {size};\n"
            ),
        )
        .unwrap();
        println!("cargo:rerun-if-changed={}", manifest.display());
    }
    let build = root.join("build/native/reader-ocr");
    let run = |command: &mut Command| {
        let status = command.status().expect("start OCR build command");
        assert!(status.success(), "OCR build failed: {command:?}");
    };
    let python = if cfg!(windows) { "python" } else { "python3" };
    run(Command::new(python).arg(root.join("scripts/bootstrap_image_reading.py")));
    let catalog = fs::read_to_string(root.join("deps/image_reading_models.tsv"))
        .expect("read OCR model catalog");
    let mut models = String::from("match key {\n");
    for row in catalog
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        // The bootstrap validates all keys, bytes and hashes against the pinned catalog.
        let key = row.split('\t').next().unwrap();
        let path = root
            .join(".work/resources/tessdata")
            .join(format!("{key}.traineddata"));
        writeln!(
            models,
            "{key:?} => Some(include_bytes!({:?})),",
            path.to_str().unwrap()
        )
        .expect("write embedded OCR model reference");
        println!("cargo:rerun-if-changed={}", path.display());
    }
    models.push_str("_ => None,\n}\n");
    fs::write(out.join("ocr_models.rs"), models).expect("write embedded OCR model map");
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
    compile
        .arg("--build")
        .arg(&build)
        .args(["--parallel", "8", "--target", "pdf_ocr"]);
    if cfg!(windows) {
        compile.args(["--config", "Release"]);
    }
    run(&mut compile);
    let bin = build.join("bin");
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
        "deps/patches",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(input).display());
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {}
