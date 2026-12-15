#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub(crate) use macos::open;
#[cfg(windows)]
pub(crate) use windows::open;

#[derive(Clone, Copy)]
pub(crate) enum FileKind {
    Pdf,
    Model,
}

impl FileKind {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Pdf => "PDFを開く",
            Self::Model => "モデルを選択",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Pdf => "PDF (*.pdf)",
            Self::Model => "GGUF モデル (*.gguf)",
        }
    }

    pub(crate) fn accepts(self, path: &std::path::Path) -> bool {
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(self.extension()))
    }

    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Model => "gguf",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FileKind;
    use std::path::Path;

    #[test]
    fn accepts_only_the_requested_file_type() {
        for (kind, valid, other) in [
            (FileKind::Pdf, "資料.PdF", "model.gguf"),
            (FileKind::Model, "モデル.GGUF", "book.pdf"),
        ] {
            assert!(kind.accepts(Path::new(valid)));
            assert!(!kind.accepts(Path::new(other)));
            assert!(!kind.accepts(Path::new("no-extension")));
            assert!(!kind.accepts(Path::new(&format!("{valid}.txt"))));
        }
    }
}
