#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(windows, target_os = "macos"))]
mod file_dialog;
#[cfg(windows)]
mod file_picker;
#[cfg(any(windows, target_os = "macos"))]
mod input;
#[cfg(windows)]
mod open_pdf_dialog;
#[cfg(any(windows, target_os = "macos"))]
mod paper;
#[cfg(any(windows, target_os = "macos"))]
mod viewer;
#[cfg(target_os = "macos")]
fn configure_defaults() {
    use objc2_foundation::{
        NSArgumentDomain, NSDictionary, NSMutableDictionary, NSNumber, NSString, NSUserDefaults,
        ns_string,
    };
    // AppKit's open panel records its last directory and window geometry in the
    // app's defaults. Make CFPreferences read-only before AppKit starts.
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn _CFPrefsSetReadOnly(flag: u8);
    }
    unsafe { _CFPrefsSetReadOnly(1) };
    let defaults = NSUserDefaults::standardUserDefaults();
    let off = NSNumber::numberWithBool(false);
    let flags = NSDictionary::<NSString>::from_slices(
        &[ns_string!("NSAutoFillHeuristicControllerEnabled"), ns_string!("ApplePersistence")],
        &[&off, &off],
    );
    // Keep AppKit window restoration and GPUI autofill preferences process-local.
    // Preserve the other launch arguments while taking precedence over saved defaults.
    unsafe {
        let args = NSMutableDictionary::new();
        args.addEntriesFromDictionary(&defaults.volatileDomainForName(NSArgumentDomain));
        args.addEntriesFromDictionary(&flags);
        defaults.setVolatileDomain_forName(&args, NSArgumentDomain);
    }
}

#[cfg(any(windows, target_os = "macos"))]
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
    #[cfg(all(windows, feature = "bench-support"))]
    if first.as_deref() == Some(std::ffi::OsStr::new("--internal-benchmark")) {
        if let Err(error) = viewer::benchmark::run(args) {
            eprintln!("benchmark: {error}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "macos")]
    configure_defaults();
    let initial = first.map(std::path::PathBuf::from);
    if let Err(error) = viewer::run(
        initial,
        #[cfg(all(windows, feature = "bench-support"))]
        None,
    ) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!("This viewer targets Windows and macOS.");
}
