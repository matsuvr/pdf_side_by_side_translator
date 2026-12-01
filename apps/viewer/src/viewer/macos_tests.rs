use super::Viewer;
use gpui::{ClipboardItem, TestAppContext, WindowHandle};
use pdf_reader::{Phase, Reader};
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

fn translated_page(window: WindowHandle<Viewer>, cx: &mut TestAppContext, page: u32) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        cx.run_until_parked();
        let translation = cx.read(|cx| {
            let viewer = window.read(cx).unwrap();
            assert_ne!(viewer.view.phase, Phase::Error, "{}", viewer.view.message);
            (viewer.view.page == page && viewer.view.phase == Phase::Ready)
                .then(|| viewer.body().to_owned())
        });
        if let Some(text) = translation {
            return text;
        }
        assert!(Instant::now() < deadline, "waiting for page {page}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
#[ignore = "requires Metal and PDF_READER_TEST_MODEL"]
fn mac_shortcuts_navigate_and_copy_read_only_translations(cx: &mut TestAppContext) {
    // Translation and PDF rendering wake the GPUI test executor from OS threads.
    cx.executor().allow_parking();
    let model = std::env::var_os("PDF_READER_TEST_MODEL").unwrap();
    let (reader, changes) = Reader::for_viewport(model.into()).unwrap();
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/P01-simple.pdf");
    cx.update(crate::input::bind);
    let window = cx.add_window(|w, cx| Viewer::new(reader, changes, Some(path), w, cx));
    let first = translated_page(window, cx, 1);
    assert!(first.contains('3'));
    cx.simulate_keystrokes(window.into(), "right");
    let second = translated_page(window, cx, 2);
    assert!(second.contains("12"));

    window
        .update(cx, |v, w, cx| v.body_focus.focus(w, cx))
        .unwrap();
    cx.simulate_keystrokes(window.into(), "cmd-a cmd-c");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(second.clone())
    );
    cx.write_to_clipboard(ClipboardItem::new_string("replacement".into()));
    cx.simulate_keystrokes(window.into(), "cmd-v backspace delete cmd-x cmd-z a");
    assert_eq!(
        cx.read(|cx| window.read(cx).unwrap().body().to_owned()),
        second
    );
    cx.simulate_keystrokes(window.into(), "cmd-[");
    assert_eq!(translated_page(window, cx, 1), first);
}
