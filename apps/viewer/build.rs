#[cfg(windows)]
fn main() {
    use std::{env, path::PathBuf, process::Command};

    let target = env::var("TARGET").unwrap();
    let sdk = find_msvc_tools::find_windows_sdk(target.split('-').next().unwrap())
        .expect("locate the Windows SDK");
    let rc = sdk
        .path()
        .map(|path| path.join("rc.exe"))
        .find(|path| path.is_file())
        .expect("locate the Windows resource compiler");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("viewer.res");
    let status = Command::new(rc)
        .current_dir("../windows")
        .args(["/nologo", "/fo"])
        .arg(&out)
        .arg("viewer.rc")
        .status()
        .expect("start LLVM resource compiler");
    assert!(status.success(), "compile viewer resources");
    println!("cargo:rerun-if-changed=../windows/viewer.rc");
    println!("cargo:rerun-if-changed=../windows/app.manifest");
    println!("cargo:rerun-if-changed=../../resources/app-icon.ico");
    println!("cargo:rustc-link-arg={}", out.display());
}

#[cfg(target_os = "macos")]
fn main() {
    println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path/../Frameworks");
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {}
