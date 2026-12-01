use super::FileKind;
use block2::RcBlock;
use gpui::Window;
use objc2::{ClassType, msg_send, rc::Retained};
use objc2_app_kit::{NSModalResponseCancel, NSModalResponseOK, NSOpenPanel, NSView};
use objc2_foundation::{NSArray, NSString};
use objc2_uniform_type_identifiers::UTType;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::path::PathBuf;

pub(crate) fn open(
    window: &Window,
    kind: FileKind,
) -> Result<async_channel::Receiver<Result<Option<PathBuf>, String>>, String> {
    let handle = HasWindowHandle::window_handle(window).map_err(|error| error.to_string())?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return Err("ビューアーのウィンドウを取得できませんでした。".into());
    };
    // GPUI supplies its live NSView on the AppKit main thread.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let owner = view
        .window()
        .ok_or("ビューアーのウィンドウを取得できませんでした。")?;
    // AppKit can return nil despite the nonnull annotation in the SDK.
    let panel: Option<Retained<NSOpenPanel>> =
        unsafe { msg_send![NSOpenPanel::class(), openPanel] };
    let panel = panel.ok_or("ファイル選択画面を開けませんでした。")?;
    let file_type = UTType::typeWithFilenameExtension(&NSString::from_str(kind.extension()))
        .ok_or("ファイルの種類を取得できませんでした。")?;
    panel.setAllowedContentTypes(&NSArray::from_slice(&[&*file_type]));
    panel.setMessage(Some(&NSString::from_str(kind.title())));
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setCanCreateDirectories(false);
    panel.setAllowsMultipleSelection(false);

    let (send, receive) = async_channel::bounded(1);
    let selection = panel.clone();
    let done = RcBlock::new(move |response| {
        let result = if response == NSModalResponseOK {
            selection
                .URL()
                .and_then(|url| url.to_file_path())
                .map(Some)
                .ok_or_else(|| "選択したファイルの場所を取得できませんでした。".to_string())
        } else if response == NSModalResponseCancel {
            Ok(None)
        } else {
            Err("ファイル選択画面を開けませんでした。".into())
        };
        let _ = send.try_send(result);
    });
    panel.beginSheetModalForWindow_completionHandler(&owner, &done);
    Ok(receive)
}
