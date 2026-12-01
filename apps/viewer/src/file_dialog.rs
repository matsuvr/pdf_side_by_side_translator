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

#[cfg(target_os = "macos")]
pub(crate) mod macos;
