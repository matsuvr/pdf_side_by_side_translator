use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};

use super::FileKind;
use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND},
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize,
        },
        UI::Shell::{
            Common::COMDLG_FILTERSPEC, FOS_DONTADDTORECENT, FOS_FORCEFILESYSTEM, FileOpenDialog,
            IFileOpenDialog, SIGDN_FILESYSPATH,
        },
    },
    core::{HRESULT, HSTRING, PCWSTR},
};

pub(crate) fn open(
    window: &Window,
    kind: FileKind,
) -> Result<async_channel::Receiver<Result<Option<PathBuf>, String>>, String> {
    let window_handle =
        HasWindowHandle::window_handle(window).map_err(|error| error.to_string())?;
    let RawWindowHandle::Win32(owner) = window_handle.as_raw() else {
        return Err("ビューアーのウィンドウを取得できませんでした。".into());
    };
    let hwnd = owner.hwnd.get();
    let (send, receive) = async_channel::bounded(1);
    std::thread::Builder::new()
        .name("open-file-dialog".into())
        .spawn(move || {
            let result = select(HWND(hwnd as _), kind).map_err(|error| error.to_string());
            let _ = send.try_send(result);
        })
        .map_err(|error| error.to_string())?;
    Ok(receive)
}

struct Apartment;

impl Apartment {
    fn new() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn select(owner: HWND, kind: FileKind) -> windows::core::Result<Option<PathBuf>> {
    let _apartment = Apartment::new()?;
    let label = HSTRING::from(kind.label());
    let pattern = HSTRING::from(format!("*.{}", kind.extension()));
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let options = dialog.GetOptions()?;
        dialog.SetOptions(options | FOS_FORCEFILESYSTEM | FOS_DONTADDTORECENT)?;
        dialog.SetTitle(&HSTRING::from(kind.title()))?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: PCWSTR(label.as_ptr()),
            pszSpec: PCWSTR(pattern.as_ptr()),
        }])?;
        dialog.SetDefaultExtension(&HSTRING::from(kind.extension()))?;
        if let Err(error) = dialog.Show(Some(owner)) {
            return if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                Ok(None)
            } else {
                Err(error)
            };
        }

        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = PathBuf::from(OsString::from_wide(name.as_wide()));
        CoTaskMemFree(Some(name.0.cast()));
        Ok(Some(path))
    }
}
