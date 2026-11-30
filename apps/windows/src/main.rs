#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod file_picker;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod open_pdf_dialog;
#[cfg(windows)]
mod paper;
#[cfg(windows)]
mod viewer;
#[cfg(windows)]
fn main() {
    #[cfg(feature = "tracy")]
    {
        profiling::tracy_client::Client::start();
        profiling::register_thread!("viewer UI");
    }
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    if first.as_deref() == Some(std::ffi::OsStr::new("--internal-ocr-worker")) {
        let status = args
            .next()
            .and_then(|arg| arg.into_string().ok())
            .map_or(1, |arg| pdf_reader::run_ocr_worker(&arg));
        std::process::exit(status);
    }
    #[cfg(feature = "bench-support")]
    if first.as_deref() == Some(std::ffi::OsStr::new("--internal-benchmark")) {
        if let Err(error) = viewer::benchmark::run(args) {
            eprintln!("benchmark: {error}");
            std::process::exit(1);
        }
        return;
    }
    let initial = first.map(std::path::PathBuf::from);
    if let Err(error) = viewer::run(
        initial,
        #[cfg(feature = "bench-support")]
        None,
    ) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This viewer targets Windows.");
}
