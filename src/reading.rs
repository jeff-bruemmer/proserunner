//! Reads the text of each input to check: files and standard input.
//!
//! A file that isn't UTF-8 is an error when it was named on the command
//! line, and skipped when a walk found it. Standard input follows the
//! same size and UTF-8 rules as a named file.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use crate::ctx::Ctx;
use crate::error::{Error, Result};
use crate::scan::Format;
use crate::walk::{self, Input};

/// What standard input is called in a report and an error.
pub const STDIN_NAME: &str = "<stdin>";

/// An input read, with what checking it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_enums,
    reason = "closed: the input's text, or a reason it was skipped"
)]
pub enum Read {
    /// The input's text, ready to lint.
    Text {
        /// The path as shown in the report.
        display: String,
        /// The file it belongs to, absolute; `None` for standard input.
        path: Option<PathBuf>,
        /// What to read it as.
        format: Format,
        /// The text.
        source: String,
    },
    /// The input was skipped, with the reason to show.
    Skipped(String),
}

/// Reads an input's text. A run reads its inputs in parallel, so an
/// implementation can be shared between threads.
pub trait Reading: Send + Sync {
    /// Reads `input`. A named file that isn't text is an error; one a walk
    /// found is skipped.
    fn read(&self, input: &Input) -> Result<Read>;
}

/// How standard input is shown and read.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Stdin {
    /// What a report calls it.
    pub display: String,
    /// `--stdin-filename`, absolute, so config and ignores apply.
    pub path: Option<PathBuf>,
    /// What to read it as.
    pub format: Format,
}

impl Stdin {
    /// Standard input shown as `display`, belonging to `path` when given.
    pub fn new(display: impl Into<String>, path: Option<PathBuf>, format: Format) -> Self {
        Stdin {
            display: display.into(),
            path,
            format,
        }
    }
}

/// Reads files and standard input from the filesystem.
#[derive(Debug)]
pub struct Files<'a> {
    ctx: &'a Ctx,
    stdin: &'a Stdin,
    /// The files named on the command line, absolute.
    named: &'a HashSet<PathBuf>,
}

impl<'a> Files<'a> {
    /// A reader for `stdin` and for files, `named` keyed by absolute path.
    pub fn new(ctx: &'a Ctx, stdin: &'a Stdin, named: &'a HashSet<PathBuf>) -> Self {
        Files { ctx, stdin, named }
    }
}

impl Reading for Files<'_> {
    fn read(&self, input: &Input) -> Result<Read> {
        match input {
            Input::Stdin => self.stdin_text(),
            Input::File { path, format } => self.file(path, *format),
        }
    }
}

impl Files<'_> {
    /// A file's text, as a named file or one a walk found.
    fn file(&self, path: &Path, format: Format) -> Result<Read> {
        let absolute = self.ctx.absolute(path);
        let named = self.named.contains(&absolute);
        let bytes = fs::read(path).map_err(|e| Error::io(path, e))?;
        text(
            bytes,
            path,
            self.ctx.display(path),
            Some(absolute),
            format,
            named,
        )
    }

    /// Standard input as a named input: too large and not text are errors.
    fn stdin_text(&self) -> Result<Read> {
        // A byte past the limit is enough to know it's too large.
        let mut bytes = Vec::new();
        io::stdin()
            .take(walk::MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Error::io(STDIN_NAME, e))?;
        self.stdin_source(bytes)
    }

    /// Standard input's `bytes`, so its rules are tested without a pipe.
    fn stdin_source(&self, bytes: Vec<u8>) -> Result<Read> {
        if bytes.len() as u64 > walk::MAX_FILE_BYTES {
            return Err(Error::TooLarge(STDIN_NAME.into()));
        }
        text(
            bytes,
            Path::new(STDIN_NAME),
            self.stdin.display.clone(),
            self.stdin.path.clone(),
            self.stdin.format,
            /*named=*/ true,
        )
    }
}

/// `bytes` as text. One that isn't UTF-8 is an error when `named`, and
/// skipped when a walk found it. `origin` is how the input was named.
fn text(
    bytes: Vec<u8>,
    origin: &Path,
    display: String,
    path: Option<PathBuf>,
    format: Format,
    named: bool,
) -> Result<Read> {
    match String::from_utf8(bytes) {
        Ok(source) => Ok(Read::Text {
            display,
            path,
            format,
            source,
        }),
        Err(_) if named => Err(Error::NotText(origin.to_path_buf())),
        Err(_) => Ok(Read::Skipped(format!(
            "{}: skipped, {}",
            origin.display(),
            Error::NOT_TEXT
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn ctx(root: &Path) -> Ctx {
        Ctx::new(root.to_path_buf(), None, None, true)
    }

    fn stdin() -> Stdin {
        Stdin::new(STDIN_NAME, None, Format::Markdown)
    }

    fn read_file(reader: &Files<'_>, path: &Path) -> Result<Read> {
        reader.read(&Input::File {
            path: path.to_path_buf(),
            format: Format::Markdown,
        })
    }

    #[test]
    fn a_file_is_read_as_text() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("a.md");
        fs::write(&path, "Clean text.\n").unwrap();
        let named = HashSet::from([path.clone()]);
        let (ctx, stdin) = (ctx(root), stdin());
        let reader = Files::new(&ctx, &stdin, &named);
        assert_eq!(
            read_file(&reader, &path).unwrap(),
            Read::Text {
                display: "a.md".into(),
                path: Some(path),
                format: Format::Markdown,
                source: "Clean text.\n".into(),
            }
        );
    }

    #[test]
    fn a_named_file_that_isnt_text_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("latin1.md");
        fs::write(&path, b"caf\xe9\n").unwrap();
        let named = HashSet::from([path.clone()]);
        let (ctx, stdin) = (ctx(root), stdin());
        let reader = Files::new(&ctx, &stdin, &named);
        assert!(matches!(
            read_file(&reader, &path),
            Err(Error::NotText(p)) if p == path
        ));
    }

    #[test]
    fn a_walked_file_that_isnt_text_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("latin1.md");
        fs::write(&path, b"caf\xe9\n").unwrap();
        let named = HashSet::new();
        let (ctx, stdin) = (ctx(root), stdin());
        let reader = Files::new(&ctx, &stdin, &named);
        assert_eq!(
            read_file(&reader, &path).unwrap(),
            Read::Skipped(format!("{}: skipped, {}", path.display(), Error::NOT_TEXT))
        );
    }

    #[test]
    fn standard_input_is_text_under_the_size_limit() {
        let named = HashSet::new();
        let (ctx, stdin) = (ctx(Path::new("/work")), stdin());
        let reader = Files::new(&ctx, &stdin, &named);
        assert_eq!(
            reader.stdin_source(b"Clean text.\n".to_vec()).unwrap(),
            Read::Text {
                display: STDIN_NAME.into(),
                path: None,
                format: Format::Markdown,
                source: "Clean text.\n".into(),
            }
        );
        assert!(matches!(
            reader.stdin_source(b"caf\xe9\n".to_vec()),
            Err(Error::NotText(p)) if p == Path::new(STDIN_NAME)
        ));
        let too_large = vec![b'a'; walk::MAX_FILE_BYTES as usize + 1];
        assert!(matches!(
            reader.stdin_source(too_large),
            Err(Error::TooLarge(p)) if p == Path::new(STDIN_NAME)
        ));
    }
}
