use std::{
    fs, io,
    path::{Path, PathBuf},
};

use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;

pub struct FilePicker {
    pub model: bool,
    pub directory: PathBuf,
    pub entries: Vec<Entry>,
    pub error: Option<String>,
}

pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub directory: bool,
}

impl FilePicker {
    pub fn new(model: bool, start: Option<&Path>) -> Self {
        let mut picker = Self {
            model,
            directory: PathBuf::new(),
            entries: Vec::new(),
            error: None,
        };
        let start = start
            .and_then(|path| std::path::absolute(path).ok())
            .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
            .unwrap_or_default();
        if let Err(error) = picker.browse(start) {
            let _ = picker.browse(PathBuf::new());
            picker.error = Some(error.to_string());
        }
        picker
    }

    pub fn extension(&self) -> &str {
        if self.model { "gguf" } else { "pdf" }
    }

    pub fn accepts(&self, path: &Path) -> bool {
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(self.extension()))
    }

    pub fn browse(&mut self, directory: PathBuf) -> io::Result<()> {
        let mut entries = Vec::new();
        if directory.as_os_str().is_empty() {
            let drives = unsafe { GetLogicalDrives() };
            if drives == 0 {
                return Err(io::Error::last_os_error());
            }
            for (index, letter) in ('A'..='Z').enumerate() {
                if drives & (1 << index) != 0 {
                    let name = format!("{letter}:\\");
                    entries.push(Entry {
                        path: PathBuf::from(&name),
                        name,
                        directory: true,
                    });
                }
            }
        } else {
            for entry in fs::read_dir(&directory)?.filter_map(Result::ok) {
                let path = entry.path();
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let is_directory = kind.is_dir() || (kind.is_symlink() && path.is_dir());
                if is_directory || self.accepts(&path) {
                    entries.push(Entry {
                        name: entry.file_name().to_string_lossy().into_owned(),
                        path,
                        directory: is_directory,
                    });
                }
            }
            entries.sort_unstable_by(|a, b| {
                b.directory
                    .cmp(&a.directory)
                    .then_with(|| a.name.cmp(&b.name))
            });
        }
        self.directory = directory;
        self.entries = entries;
        self.error = None;
        Ok(())
    }
}
