//! The output formats: what flags and config call each one, whether the
//! summary line goes with it, and its writer.

use std::fmt::{self, Display, Formatter};
use std::io::{self, Write};
use std::path::Path;

use clap::ValueEnum;
use serde::Deserialize;

use super::{checkstyle, github, group, json, plain, sarif, table, verbose};
use crate::report::Report;

/// How issues are printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Output {
    /// Issues grouped under each file, numbered
    #[default]
    Group,
    /// One issue per line: path:line:col: [n] "match" -> message (rule)
    #[expect(
        rustdoc::broken_intra_doc_links,
        reason = "also --help's and the schema's text, which would show an escaped [n]"
    )]
    Plain,
    /// A Markdown table
    Table,
    /// A Markdown report with each issue's line, suggestions and explanation
    Verbose,
    /// Machine-readable, versioned
    Json,
    /// SARIF 2.1.0, for code scanning
    Sarif,
    /// GitHub Actions annotations
    Github,
    /// Checkstyle XML, for reviewdog, Jenkins and other CI tools
    Checkstyle,
}

impl Output {
    /// Every output format, in the order `--output` lists them.
    pub fn all() -> impl Iterator<Item = Output> {
        Output::value_variants().iter().copied()
    }

    /// What `--output` and config call it.
    pub fn as_str(self) -> &'static str {
        match self {
            Output::Group => "group",
            Output::Plain => "plain",
            Output::Table => "table",
            Output::Verbose => "verbose",
            Output::Json => "json",
            Output::Sarif => "sarif",
            Output::Github => "github",
            Output::Checkstyle => "checkstyle",
        }
    }

    /// Whether the summary line ("Found 3 issues.") goes to standard
    /// error after the report. Formats for programs go without, and
    /// `verbose` has its own.
    pub fn has_summary(self) -> bool {
        matches!(self, Output::Group | Output::Table)
    }

    /// Whether [`write_styled`] styles this format: only `group`, the
    /// format for people. The others are the same either way.
    pub fn has_styles(self) -> bool {
        matches!(self, Output::Group)
    }

    /// Writes `report`; `cwd` is what relative paths in it are relative
    /// to, and `styled` says whether to add ANSI styles. A new format is a
    /// variant, an arm here and in [`Output::as_str`], and its writer.
    fn print(
        self,
        out: &mut dyn Write,
        report: &Report<'_>,
        cwd: &Path,
        styled: bool,
    ) -> io::Result<()> {
        match self {
            Output::Group => group::write(out, report, styled),
            Output::Plain => plain::write(out, report),
            Output::Table => table::write(out, report),
            Output::Verbose => verbose::write(out, report),
            Output::Json => json::write(out, report),
            Output::Sarif => sarif::write(out, report, cwd),
            Output::Github => github::write(out, report, cwd),
            Output::Checkstyle => checkstyle::write(out, report, cwd),
        }
    }
}

impl Display for Output {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

/// Writes `report` in `format`. `cwd` is what relative paths in the
/// report are relative to; SARIF, GitHub and Checkstyle need it.
pub fn write(
    out: &mut dyn Write,
    report: &Report<'_>,
    format: Output,
    cwd: &Path,
) -> io::Result<()> {
    format.print(out, report, cwd, false)
}

/// Like [`write()`], with ANSI styles in the formats that
/// [`Output::has_styles`] names. They're written whatever `out` is, so
/// pass a stream that drops them where they don't belong, such as
/// `anstream::AutoStream`.
pub fn write_styled(
    out: &mut dyn Write,
    report: &Report<'_>,
    format: Output,
    cwd: &Path,
) -> io::Result<()> {
    format.print(out, report, cwd, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_names_are_the_ones_flags_and_config_take() {
        for &output in Output::value_variants() {
            let flag = output.to_possible_value().map(|v| v.get_name().to_owned());
            assert_eq!(flag.as_deref(), Some(output.as_str()));
            let config: Output = serde_json::from_value(output.as_str().into()).unwrap();
            assert_eq!(config, output);
        }
    }
}
