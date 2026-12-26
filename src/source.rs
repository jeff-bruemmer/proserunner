//! A document to check, as text: what it's called, where it is, and what
//! to read it as. Reading makes one, checking takes it, and the report
//! shows it.

use std::path::PathBuf;

use crate::scan::Format;

/// A document's text, and what a run knows about it before checking it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Source {
    /// How the path is shown: relative to the working directory when it's
    /// under it, `~/…` under the home directory, otherwise as given.
    pub display: String,
    /// The file it belongs to, absolute, so config and ignores for it
    /// apply; `None` for standard input.
    pub path: Option<PathBuf>,
    /// What to read it as.
    pub format: Format,
    /// The whole text.
    pub text: String,
}

impl Source {
    /// A document; see the fields for each part.
    pub fn new(
        display: impl Into<String>,
        path: Option<PathBuf>,
        format: Format,
        text: impl Into<String>,
    ) -> Self {
        Source {
            display: display.into(),
            path,
            format,
            text: text.into(),
        }
    }
}
