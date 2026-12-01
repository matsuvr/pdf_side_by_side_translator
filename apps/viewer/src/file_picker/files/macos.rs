use super::{COMPUTER, Entry, Place};
use std::{
    cmp::Ordering,
    fs, io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

impl Entry {
    pub fn compare_name(&self, other: &Self) -> Ordering {
        self.search_name
            .cmp(&other.search_name)
            .then_with(|| self.name.cmp(&other.name))
    }

    pub fn modified_label(&self) -> String {
        let timestamp = self.modified as libc::time_t;
        let mut local = std::mem::MaybeUninit::uninit();
        if timestamp == 0 || unsafe { libc::localtime_r(&timestamp, local.as_mut_ptr()) }.is_null()
        {
            return String::new();
        }
        let time = unsafe { local.assume_init() };
        format!(
            "{:04}/{:02}/{:02} {:02}:{:02}",
            time.tm_year + 1900,
            time.tm_mon + 1,
            time.tm_mday,
            time.tm_hour,
            time.tm_min
        )
    }
}

pub(super) fn modified(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

pub(super) fn drives() -> io::Result<Vec<Entry>> {
    let root = PathBuf::from("/");
    let volumes = fs::read_dir("/Volumes")?;
    let mut paths = vec![root.clone()];
    paths.extend(
        volumes
            .filter_map(Result::ok)
            .map(|v| v.path())
            .filter(|p| p.is_dir() && p.canonicalize().ok().as_ref() != Some(&root)),
    );
    Ok(paths
        .into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned();
            Entry {
                path,
                search_name: name.to_lowercase(),
                name,
                folder: true,
                modified: 0,
                size: 0,
            }
        })
        .collect())
}

pub(in crate::file_picker) fn places() -> Vec<Place> {
    let mut places = Vec::new();
    if let Some(home) = std::env::home_dir() {
        for (label, icon, dir) in [
            ("ホーム", "home", ""),
            ("デスクトップ", "desktop", "Desktop"),
            ("ダウンロード", "downloads", "Downloads"),
            ("書類", "documents", "Documents"),
            ("ピクチャ", "pictures", "Pictures"),
        ] {
            places.push(Place {
                label,
                icon,
                path: home.join(Path::new(dir)),
            });
        }
    }
    places.push(Place {
        label: COMPUTER,
        icon: "computer",
        path: PathBuf::new(),
    });
    places
}
