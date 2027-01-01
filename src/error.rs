//! The one error type: every failure a run reports is an [`Error`], and
//! [`Result`] defaults to it.

use std::error;
use std::fmt::{self, Display, Formatter};
use std::io;
use std::ops::Deref;
use std::path::PathBuf;
use std::result;
use std::slice;

use crate::english;
use crate::scan::Format;

/// Every failure a run can report. `main` alone turns these into messages
/// and exit status 2.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
#[must_use]
pub enum Error {
    /// A file or directory that couldn't be read or written.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file or directory.
        path: PathBuf,
        /// Why it couldn't be.
        #[source]
        source: io::Error,
    },

    /// A path to check, or `--config`'s, that doesn't exist.
    #[error("{}: no such file or directory", .0.display())]
    NotFound(PathBuf),

    /// A file named to check whose format proserunner doesn't read.
    #[error("{}: {}", .0.display(), unsupported())]
    Unsupported(PathBuf),

    /// A file named to check, or standard input, over
    /// [`MAX_FILE_BYTES`](crate::walk::MAX_FILE_BYTES).
    #[error("{}: {}", .0.display(), Error::TOO_LARGE)]
    TooLarge(PathBuf),

    /// A file named to check that isn't UTF-8.
    #[error("{}: {}", .0.display(), Error::NOT_TEXT)]
    NotText(PathBuf),

    /// A document that its format's parser can't read.
    #[error("{origin}: not checked, because {why}")]
    Unread {
        /// How its path is shown.
        origin: String,
        /// Why it can't.
        why: String,
    },

    /// A rule file that doesn't parse or validate.
    #[error("{origin}: {message}")]
    Rule {
        /// A path, or `default/<name>` for a built-in.
        origin: String,
        /// What's wrong.
        message: String,
    },

    /// A config or ignore file that doesn't parse or validate.
    #[error("{origin}: {message}")]
    Config {
        /// How its path is shown.
        origin: String,
        /// What's wrong.
        message: String,
    },

    /// An inline control comment that doesn't parse, or names a rule that
    /// doesn't exist.
    #[error("{origin}: {message}")]
    Control {
        /// `file:line:column`.
        origin: String,
        /// What's wrong.
        message: String,
    },

    /// A proserunner 0.8 file that doesn't convert, or whose conversion
    /// would overwrite a file.
    #[error("{0}")]
    Migrate(String),

    /// A command line or environment proserunner can't run with.
    #[error("{0}")]
    Usage(String),

    /// A policy given with rules it wasn't made for, whose issues it would
    /// read as other rules'.
    #[error("the policy was made for other rules than the ones to check with")]
    Mismatched,

    /// Every mistake one pass found, such as each unknown rule id in a
    /// config, not only the first. Shown one per line; [`Error::each`]
    /// lists them.
    #[error("{}", lines(.0))]
    Several(Vec<Error>),
}

impl Error {
    /// Why a file over [`MAX_FILE_BYTES`](crate::walk::MAX_FILE_BYTES)
    /// isn't checked.
    pub const TOO_LARGE: &str = "files must be under 10 MB";

    /// Why a file that isn't UTF-8 isn't checked.
    pub const NOT_TEXT: &str = "not UTF-8 text";

    /// An [`Error::Io`].
    pub fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }

    /// An [`Error::Rule`].
    pub fn rule(origin: impl Into<String>, message: impl Into<String>) -> Self {
        Error::Rule {
            origin: origin.into(),
            message: message.into(),
        }
    }

    /// An [`Error::Config`].
    pub fn config(origin: impl Into<String>, message: impl Into<String>) -> Self {
        Error::Config {
            origin: origin.into(),
            message: message.into(),
        }
    }

    /// The errors this one stands for: those of an [`Error::Several`], or
    /// itself.
    pub fn each(&self) -> &[Error] {
        match self {
            Error::Several(errors) => errors,
            one => slice::from_ref(one),
        }
    }

    /// `Ok` when nothing went wrong; otherwise the one error, or an
    /// [`Error::Several`] of them all.
    pub(crate) fn all(mut errors: Vec<Error>) -> Result<()> {
        match errors.len() {
            0 => Ok(()),
            1 => Err(errors.remove(0)),
            _ => Err(Error::Several(errors)),
        }
    }
}

/// Each error on a line of its own.
fn lines(errors: &[Error]) -> String {
    let lines: Vec<String> = errors.iter().map(Error::to_string).collect();
    lines.join("\n")
}

/// Why proserunner doesn't read a file.
fn unsupported() -> String {
    let dotted: Vec<String> = Format::extensions().map(|e| format!(".{e}")).collect();
    format!(
        "unsupported file type (proserunner reads {}, and what config's [formats] maps)",
        english::and_list(&dotted)
    )
}

/// What's wrong with a value, before anything says where the value is: a
/// message that an [`Error`] gives an origin, as [`Error::config`] does.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Mistake(String);

impl Mistake {
    /// A mistake that `message` describes.
    pub fn new(message: impl Into<String>) -> Self {
        Mistake(message.into())
    }

    /// What's wrong.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for Mistake {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl error::Error for Mistake {}

impl Deref for Mistake {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl From<String> for Mistake {
    fn from(message: String) -> Self {
        Mistake(message)
    }
}

impl From<&str> for Mistake {
    fn from(message: &str) -> Self {
        Mistake(message.to_owned())
    }
}

impl From<Mistake> for String {
    fn from(mistake: Mistake) -> Self {
        mistake.0
    }
}

impl PartialEq<str> for Mistake {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for Mistake {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

/// A `Result` whose error is, unless given, an [`Error`].
pub type Result<T, E = Error> = result::Result<T, E>;
