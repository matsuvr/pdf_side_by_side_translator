#[cfg(target_os = "macos")]
#[path = "../../scripts/llama-build.rs"]
mod llama_build;

#[cfg(any(windows, target_os = "macos"))]
fn sha256_bytes(hex: &str) -> [u8; 32] {
    assert_eq!(hex.len(), 64);
    std::array::from_fn(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("SHA-256 byte"))
}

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
        let digest = sha256_bytes(catalog["sha256"].as_str().unwrap());
        let size = catalog["bytes"].as_u64().unwrap();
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
    let mut models = String::from("match name {\n");
    for row in catalog
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let mut fields = row.split('\t');
        let name = format!("{}.traineddata", fields.next().expect("OCR model key"));
        let digest = sha256_bytes(fields.nth(2).expect("bundled OCR model digest"));
        let path = root.join(".work/resources/tessdata").join(&name);
        let size = fs::metadata(&path).expect("prepared OCR model").len();
        writeln!(models, "{name:?} => Some(({size}, {digest:?})),")
            .expect("write OCR model metadata");
        println!("cargo:rerun-if-changed={}", path.display());
    }
    models.push_str("_ => None,\n}\n");
    fs::write(out.join("ocr_models.rs"), models).expect("write OCR model metadata");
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
    if cfg!(windows) {
        let bin = build.join("bin");
        fs::copy(bin.join("pdf_ocr.dll"), out.join("pdf_ocr.dll"))
            .expect("stage OCR library for Cargo tests");
        println!("cargo:rustc-link-search=native={}", out.display());
        println!("cargo:rustc-link-search=native={}", bin.display());
        println!("cargo:rustc-link-lib=dylib=pdf_ocr");
    } else {
        println!(
            "cargo:rustc-link-search=native={}",
            build.join("lib").display()
        );
        for lib in ["pdf_ocr", "tesseract", "leptonica", "opt_cld2"] {
            println!("cargo:rustc-link-lib=static={lib}");
        }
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
