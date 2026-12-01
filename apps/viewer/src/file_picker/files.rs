use super::FileKind;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[cfg(windows)]
#[path = "files/windows.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "files/macos.rs"]
mod platform;
pub(super) use platform::places;
pub(super) const COMPUTER: &str = if cfg!(windows) { "PC" } else { "Mac" };

pub(super) struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub search_name: String,
    #[cfg(windows)]
    sort_name: Vec<u16>,
    pub folder: bool,
    pub modified: u64,
    pub size: u64,
}

impl Entry {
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

pub(super) fn read_target(path: &Path, allow_file: bool, kind: FileKind) -> io::Result<Target> {
    if path.as_os_str().is_empty() {
        return platform::drives().map(Target::Folder);
    }
    let accepts = |path: &Path| {
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(kind.extension()))
    };
    if allow_file {
        let metadata = fs::metadata(path)?;
        if metadata.is_file() {
            return if accepts(path) {
                Ok(Target::File)
            } else {
                Err(io::Error::other(format!(
                    "{} を選択してください。",
                    kind.label()
                )))
            };
        }
    }
    let entries = fs::read_dir(path)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let file_type = entry.file_type().ok()?;
            let folder = file_type.is_dir() || (file_type.is_symlink() && path.is_dir());
            if !folder && !accepts(&path) {
                return None;
            }
            let metadata = entry.metadata().ok();
            let name = entry.file_name().to_string_lossy().into_owned();
            Some(Entry {
                path,
                search_name: name.to_lowercase(),
                #[cfg(windows)]
                sort_name: platform::wide_name(&name),
                name,
                folder,
                modified: metadata.as_ref().map_or(0, platform::modified),
                size: metadata.as_ref().map_or(0, fs::Metadata::len),
            })
        })
        .collect();
    Ok(Target::Folder(entries))
}

pub(super) struct Place {
    pub label: &'static str,
    pub icon: &'static str,
    pub path: PathBuf,
}
