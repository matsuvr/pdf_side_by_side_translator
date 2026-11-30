use std::{
    cmp::Ordering,
    ffi::OsString,
    fs, io,
    os::windows::{ffi::OsStringExt, fs::MetadataExt},
    path::{Path, PathBuf},
    ptr,
};

use windows_sys::{
    Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        Storage::FileSystem::GetLogicalDrives,
        System::{
            Com::CoTaskMemFree,
            Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx},
        },
        UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures,
            FOLDERID_Profile, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath, StrCmpLogicalW,
        },
    },
    core::GUID,
};

fn accepts_model(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
}

pub(super) struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub search_name: String,
    sort_name: Vec<u16>,
    pub folder: bool,
    pub modified: u64,
    pub size: u64,
}

impl Entry {
    pub fn compare_name(&self, other: &Self) -> Ordering {
        // Windows orders digit sequences numerically in file lists.
        let order = unsafe { StrCmpLogicalW(self.sort_name.as_ptr(), other.sort_name.as_ptr()) };
        order.cmp(&0).then_with(|| self.name.cmp(&other.name))
    }

    pub fn modified_label(&self) -> String {
        let time = FILETIME {
            dwLowDateTime: self.modified as u32,
            dwHighDateTime: (self.modified >> 32) as u32,
        };
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        if self.modified == 0
            || unsafe { FileTimeToSystemTime(&time, &mut utc) } == 0
            || unsafe { SystemTimeToTzSpecificLocalTimeEx(ptr::null(), &utc, &mut local) } == 0
        {
            return String::new();
        }
        format!(
            "{:04}/{:02}/{:02} {:02}:{:02}",
            local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
        )
    }

    pub fn size_label(&self) -> String {
        if self.folder {
            String::new()
        } else {
            format!("{} KB", self.size.div_ceil(1024))
        }
    }
}

pub(super) enum Target {
    Folder(Vec<Entry>),
    File,
}

pub(super) fn read_target(path: &Path, allow_file: bool) -> io::Result<Target> {
    if path.as_os_str().is_empty() {
        let drives = unsafe { GetLogicalDrives() };
        if drives == 0 {
            return Err(io::Error::last_os_error());
        }
        let entries = ('A'..='Z')
            .enumerate()
            .filter(|(index, _)| drives & (1 << index) != 0)
            .map(|(_, letter)| {
                let name = format!("{letter}:\\");
                Entry {
                    path: PathBuf::from(&name),
                    search_name: name.to_lowercase(),
                    sort_name: wide_name(&name),
                    name,
                    folder: true,
                    modified: 0,
                    size: 0,
                }
            })
            .collect();
        return Ok(Target::Folder(entries));
    }
    if allow_file {
        let metadata = fs::metadata(path)?;
        if metadata.is_file() {
            return if accepts_model(path) {
                Ok(Target::File)
            } else {
                Err(io::Error::other(".gguf ファイルを指定してください。"))
            };
        }
    }
    let entries = fs::read_dir(path)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let file_type = entry.file_type().ok()?;
            let folder = file_type.is_dir() || (file_type.is_symlink() && path.is_dir());
            if !folder && !accepts_model(&path) {
                return None;
            }
            let metadata = entry.metadata().ok();
            let name = entry.file_name().to_string_lossy().into_owned();
            Some(Entry {
                path,
                search_name: name.to_lowercase(),
                sort_name: wide_name(&name),
                name,
                folder,
                modified: metadata.as_ref().map_or(0, MetadataExt::last_write_time),
                size: metadata.as_ref().map_or(0, MetadataExt::file_size),
            })
        })
        .collect();
    Ok(Target::Folder(entries))
}

fn wide_name(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(super) struct Place {
    pub label: &'static str,
    pub icon: &'static str,
    pub path: PathBuf,
}

pub(super) fn places() -> Vec<Place> {
    let mut places: Vec<_> = [
        ("ホーム", "home", FOLDERID_Profile),
        ("デスクトップ", "desktop", FOLDERID_Desktop),
        ("ダウンロード", "downloads", FOLDERID_Downloads),
        ("ドキュメント", "documents", FOLDERID_Documents),
        ("ピクチャ", "pictures", FOLDERID_Pictures),
    ]
    .into_iter()
    .filter_map(|(label, icon, id)| known_folder(&id).map(|path| Place { label, icon, path }))
    .collect();
    places.push(Place {
        label: "PC",
        icon: "computer",
        path: PathBuf::new(),
    });
    places
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut path = ptr::null_mut();
    // Request the configured path without asking the shell to verify or create it.
    let result =
        unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY as u32, ptr::null_mut(), &mut path) };
    let folder = if result >= 0 && !path.is_null() {
        let length = (0..)
            .take_while(|&index| unsafe { *path.add(index) } != 0)
            .count();
        let wide = unsafe { std::slice::from_raw_parts(path, length) };
        Some(PathBuf::from(OsString::from_wide(wide)))
    } else {
        None
    };
    unsafe { CoTaskMemFree(path.cast()) };
    folder
}
