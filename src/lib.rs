//! Proserunner: a fast, customizable prose linter.
//!
//! ```text
//! walk → read → [scan → lint → policy] → report → format
//!  I/O    I/O    pure   pure    pure       pure     I/O
//!                └──────── check ───────┘
//! ```
//!
//! `scan`, `lint`, `policy`, `check` and `report` do no I/O, so editors
//! and other tools can use them directly. `check` connects scan, lint and
//! policy for one document. `config` and `ignores` read and write
//! settings; `ctx` says where.
//!
//! # Example
//!
//! Checks a Markdown string with the built-in rules and default settings,
//! and prints its issues as `proserunner check -o plain` would:
//!
//! ```
//! use std::path::Path;
//!
//! use proserunner::check::{Checker, RunSettings};
//! use proserunner::config::Config;
//! use proserunner::format::{self, Output};
//! use proserunner::ignores::Ignores;
//! use proserunner::policy::Policy;
//! use proserunner::report;
//! use proserunner::rules::{self, RuleSet};
//! use proserunner::scan::Format;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let compiled = RuleSet::compile(rules::builtin());
//! assert!(compiled.errors.is_empty());
//! let rules = compiled.rules;
//! let config = Config::default();
//! let policy = Policy::try_new(&config, &rules, Ignores::default())?;
//! let settings = RunSettings::try_new(&config)?;
//! let checker = Checker::new(&rules, &policy, &settings);
//!
//! let source = "We utilize the the tools.\n";
//! let checked = checker.check("notes.md".into(), None, Format::Markdown, source.into())?;
//! let documents = [checked.document];
//! let report = report::build(&rules, &documents);
//!
//! let mut out = Vec::new();
//! format::write(&mut out, &report, Output::Plain, Path::new("."))?;
//! assert_eq!(
//!     String::from_utf8(out)?,
//!     "notes.md:1:4: [1] \"utilize\" -> Prefer: use. (default/needless-variants)\n\
//!      notes.md:1:12: [2] \"the the\" -> Repeated word: delete one. (default/repetition)\n"
//! );
//! # Ok(())
//! # }
//! ```

pub mod check;
pub mod config;
#[doc(hidden)]
pub mod contain;
pub mod ctx;
#[doc(hidden)]
pub mod english;
pub mod error;
pub mod examples;
pub mod explain;
pub mod format;
#[doc(hidden)]
pub mod fsutil;
pub mod ignores;
pub mod lint;
#[doc(hidden)]
#[allow(clippy::exhaustive_enums, reason = "binary support, not public API")]
pub mod migrate;
pub mod policy;
pub mod prose;
pub mod report;
pub mod rules;
pub mod scan;
mod settings;
mod typo;
pub mod walk;

#[cfg(test)]
mod json_schemas;

pub use error::{Error, Result};
