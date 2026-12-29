//! Orders and numbers issues once, for every output format. Pure.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::ptr;

use crate::fix;
use crate::lint::Issue;
use crate::policy::{Suppressed, Suppression};
use crate::rules::{Level, Rule, RuleSet};
use crate::scan::{BOM, PLACEHOLDER};
use crate::source::Source;

/// A checked document and what was found in it.
#[derive(Debug)]
#[non_exhaustive]
pub struct Document {
    /// What was checked. Its text is empty after
    /// [`Document::forget_unneeded_source`] found no need for it.
    pub source: Source,
    /// What [`Policy::apply`](crate::policy::Policy::apply) kept, in source
    /// order.
    pub issues: Vec<Issue>,
    /// What it hid, with why, when it was asked to keep them (see
    /// [`Keep::suppressed`](crate::policy::Keep::suppressed)). Empty from
    /// [`Document::new`].
    pub suppressed: Vec<Suppressed>,
    /// The source's line starts, for placing offsets in it.
    index: LineIndex,
}

impl Document {
    /// A checked document; see the fields for each part.
    pub fn new(source: Source, issues: Vec<Issue>) -> Self {
        let index = LineIndex::new(&source.text);
        Document {
            source,
            issues,
            suppressed: Vec::new(),
            index,
        }
    }

    /// Drops the text when there are no issues to place or show in it. A
    /// run holds every document until it reports, and most have none.
    pub fn forget_unneeded_source(&mut self) {
        if self.issues.is_empty() && self.suppressed.is_empty() {
            self.source.text = String::new();
            self.index = LineIndex::new("");
        }
    }

    /// The source's line starts.
    #[must_use]
    pub fn index(&self) -> &LineIndex {
        &self.index
    }
}

/// Line starts, for turning byte offsets into 1-based lines and columns.
#[derive(Debug)]
pub struct LineIndex {
    starts: Vec<usize>,
}

/// A 1-based line and column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub struct Position {
    /// Lines end at each `\n`.
    pub line: usize,
    /// In characters.
    pub column: usize,
}

impl LineIndex {
    /// Finds the lines of `source`.
    #[must_use]
    pub fn new(source: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(source.match_indices('\n').map(|(i, _)| i + 1));
        LineIndex { starts }
    }

    /// Where `offset` is. Columns count characters, not counting a byte
    /// order mark.
    pub fn position(&self, source: &str, offset: usize) -> Position {
        let line = self
            .starts
            .partition_point(|&s| s <= offset)
            .saturating_sub(1);
        let start = line_start(source, self.starts[line]);
        let column = source.get(start..offset).map_or(0, |s| s.chars().count());
        Position {
            line: line + 1,
            column: column + 1,
        }
    }

    /// The bytes of 1-based lines `first` through `last`, without the
    /// final line ending.
    pub fn lines(&self, source: &str, first: usize, last: usize) -> Range<usize> {
        let start = line_start(
            source,
            self.starts
                .get(first.saturating_sub(1))
                .copied()
                .unwrap_or(0),
        );
        let end = self
            .starts
            .get(last)
            .map_or(source.len(), |&next| next.saturating_sub(1));
        let end = if source.as_bytes().get(end.wrapping_sub(1)) == Some(&b'\r') {
            end - 1
        } else {
            end
        };
        start..end.max(start)
    }
}

/// Where a line's text starts: after the byte order mark on the first line.
pub fn line_start(source: &str, start: usize) -> usize {
    if start == 0 && source.starts_with(BOM) {
        BOM.len()
    } else {
        start
    }
}

/// The 1-based UTF-16 column of byte `offset`.
pub fn utf16_column(source: &str, offset: usize) -> usize {
    let before = source.get(..offset).unwrap_or("");
    let start = line_start(source, before.rfind('\n').map_or(0, |n| n + 1));
    before.get(start..).unwrap_or("").encode_utf16().count() + 1
}

/// An issue as every output format prints it: numbered, placed and worded.
#[derive(Debug)]
#[non_exhaustive]
pub struct Reported<'report> {
    /// From 1, in report order; 0 for an issue in
    /// [`Report::suppressed`], which has none.
    pub number: usize,
    /// The document's path, as shown.
    pub file: &'report str,
    /// The document's absolute path; `None` for standard input.
    pub path: Option<&'report Path>,
    /// Where the match starts. Lines and columns count from 1.
    pub line: usize,
    /// In characters.
    pub column: usize,
    /// The position just past the match.
    pub end_line: usize,
    /// In characters.
    pub end_column: usize,
    /// The match's source bytes.
    pub span: Range<usize>,
    /// The rule that found it.
    pub rule: &'report Rule,
    /// The match as the rules saw it; see [`Reported::shown`].
    pub matched: &'report str,
    /// The rule's message, filled in.
    pub message: Cow<'report, str>,
    /// What to write instead, best first.
    pub suggestions: Vec<String>,
    /// The level that applies in this file.
    pub level: Level,
    /// The whole document.
    pub source: &'report str,
    /// The whole lines the match is on, as bytes of `source`.
    pub lines: Range<usize>,
    /// Why it wasn't reported, for an issue in [`Report::suppressed`];
    /// `None` for one that's reported.
    pub hidden: Option<Hidden<'report>>,
    /// What was found, as `lint` and `policy` left it.
    issue: &'report Issue,
    /// The document it's in.
    document: &'report Document,
}

/// Why an issue in [`Report::suppressed`] wasn't reported.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Hidden<'report> {
    /// What hid it.
    pub why: &'report Suppression,
    /// What hid it, for people: "accepted in .proserunner/config.toml",
    /// or "off by the comment on line 4".
    pub reason: String,
}

impl<'report> Reported<'report> {
    /// The match as people read it, with "…" where the rules saw a
    /// placeholder for inline code, a URL or the like.
    pub fn shown(&self) -> Cow<'report, str> {
        shown(self.matched)
    }

    /// What can replace the match in the source, best first; see
    /// [`fix::replacements`].
    pub fn replacements(&self) -> Vec<String> {
        fix::replacements(self.rule, self.source, self.issue)
    }

    /// The whole lines the match is on.
    pub fn line_text(&self) -> &str {
        self.source.get(self.lines.clone()).unwrap_or("")
    }
}

/// `matched` as people read it, with "…" for each placeholder.
fn shown(matched: &str) -> Cow<'_, str> {
    if matched.contains(PLACEHOLDER) {
        Cow::Owned(matched.replace(PLACEHOLDER, "…"))
    } else {
        Cow::Borrowed(matched)
    }
}

/// An input a run couldn't check, such as a file it can't read. Its issues,
/// if it has any, aren't in the report.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Unchecked {
    /// The input's path, as shown.
    pub file: String,
    /// The input's absolute path; `None` for standard input without one.
    pub path: Option<PathBuf>,
    /// Why it wasn't checked, naming the file.
    pub message: String,
}

impl Unchecked {
    /// An input that wasn't checked; see the fields for each part.
    pub fn new(file: impl Into<String>, path: Option<PathBuf>, message: impl Into<String>) -> Self {
        Unchecked {
            file: file.into(),
            path,
            message: message.into(),
        }
    }
}

/// Every issue of a run, numbered, for the output formats to print.
#[derive(Debug)]
#[non_exhaustive]
pub struct Report<'report> {
    /// Every document checked, with issues or without, in the order its
    /// issues are numbered.
    pub files: Vec<&'report Document>,
    /// In file, then source, order.
    pub issues: Vec<Reported<'report>>,
    /// The issues config, ignore lists and inline control hid, when the
    /// policy kept them, in file, then source, order. Each has a
    /// [`Reported::hidden`], and its `number` is 0, since it has none.
    /// The `group`, `plain` and `json` formats show them; the others are
    /// for tools that act on issues, and leave them out.
    pub suppressed: Vec<Reported<'report>>,
    /// The inputs that weren't checked. Empty from [`build`], which sees
    /// only documents. `group`, `plain` and `table` leave them out, so a
    /// caller says so another way.
    pub unchecked: Vec<Unchecked>,
}

impl<'report> Report<'report> {
    /// Each document with those of `issues` that are in it, in order, and
    /// none for a document without. `issues` are [`Report::issues`] or
    /// [`Report::suppressed`], as they are now, so a caller can filter or
    /// sort them first. Two documents shown by one name stay apart.
    pub fn by_file<'list>(
        &'list self,
        issues: &'list [Reported<'report>],
    ) -> impl Iterator<Item = (&'report Document, Vec<&'list Reported<'report>>)> {
        let mut own: HashMap<*const Document, Vec<&Reported<'report>>> = HashMap::new();
        for i in issues {
            own.entry(ptr::from_ref(i.document)).or_default().push(i);
        }
        self.files
            .iter()
            .map(move |&f| (f, own.remove(&ptr::from_ref(f)).unwrap_or_default()))
    }
}

/// An issue as [`build`] numbers it, without the work of placing and
/// wording it.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Numbered<'report> {
    /// From 1, as in [`Reported::number`].
    pub number: usize,
    /// The document it's in.
    pub document: &'report Document,
    /// The rule that found it.
    pub rule: &'report Rule,
    /// The issue.
    pub issue: &'report Issue,
}

impl<'report> Numbered<'report> {
    /// The match as people read it, as in [`Reported::shown`].
    pub fn shown(&self) -> Cow<'report, str> {
        shown(&self.issue.matched)
    }
}

/// The issues [`build`] would number, with the same numbers, for a caller
/// that needs only those.
#[must_use]
pub fn numbered<'a>(rules: &'a RuleSet, documents: &'a [Document]) -> Vec<Numbered<'a>> {
    let mut out = Vec::new();
    for group in numbering(rules, documents) {
        for (number, issue) in group.issues {
            if let Some(rule) = rules.get(issue.rule) {
                out.push(Numbered {
                    number,
                    document: group.document,
                    rule,
                    issue,
                });
            }
        }
    }
    out
}

/// One document's numbered issues, in source order, with the lines of its
/// source.
struct Numbering<'a> {
    document: &'a Document,
    issues: Vec<(usize, &'a Issue)>,
}

/// Numbers every issue a report shows, in file, then source, order,
/// leaving out issues whose rule isn't in `rules`.
fn numbering<'a>(rules: &'a RuleSet, documents: &'a [Document]) -> Vec<Numbering<'a>> {
    let mut count = 0;
    in_order(documents)
        .into_iter()
        .map(|document| {
            let issues = document
                .issues
                .iter()
                .filter(|issue| rules.get(issue.rule).is_some())
                .map(|issue| {
                    count += 1;
                    (count, issue)
                })
                .collect();
            Numbering { document, issues }
        })
        .collect()
}

/// The documents in the order a report numbers their issues: by path as
/// shown.
fn in_order(documents: &[Document]) -> Vec<&Document> {
    let mut files: Vec<&Document> = documents.iter().collect();
    files.sort_by(|a, b| a.source.display.cmp(&b.source.display));
    files
}

/// Numbers every issue in file, then source, order.
#[must_use]
pub fn build<'a>(rules: &'a RuleSet, documents: &'a [Document]) -> Report<'a> {
    let mut files = Vec::new();
    let mut issues = Vec::new();
    let mut suppressed = Vec::new();
    for group in numbering(rules, documents) {
        let doc = group.document;
        for (number, issue) in group.issues {
            if let Some(mut r) = reported(rules, doc, issue) {
                r.number = number;
                issues.push(r);
            }
        }
        for s in &doc.suppressed {
            if let Some(mut r) = reported(rules, doc, &s.issue) {
                let reason = reason(&s.why, doc);
                r.hidden = Some(Hidden {
                    why: &s.why,
                    reason,
                });
                suppressed.push(r);
            }
        }
        files.push(doc);
    }
    Report {
        files,
        issues,
        suppressed,
        unchecked: Vec::new(),
    }
}

/// An issue in `doc`, placed and worded, numbered 0 and not hidden; `None`
/// when its rule isn't in `rules`.
fn reported<'a>(rules: &'a RuleSet, doc: &'a Document, issue: &'a Issue) -> Option<Reported<'a>> {
    let rule = rules.get(issue.rule)?;
    let index = doc.index();
    let Position { line, column } = index.position(&doc.source.text, issue.span.start);
    let end = index.position(&doc.source.text, issue.span.end);
    let wording = rule.wording(issue.entry);
    let suggestions = wording
        .map(|w| w.suggestions(&issue.matched, &rule.name, &issue.args))
        .unwrap_or_default();
    let message = wording
        .map(|w| w.render(&shown(&issue.matched), &rule.name, &issue.args))
        .unwrap_or_default();
    // A match that ends a line ends where the next line starts.
    let last_line = if end.column == 1 && end.line > line {
        end.line - 1
    } else {
        end.line
    };
    Some(Reported {
        number: 0,
        file: &doc.source.display,
        path: doc.source.path.as_deref(),
        line,
        column,
        end_line: end.line,
        end_column: end.column,
        span: issue.span.clone(),
        rule,
        matched: &issue.matched,
        message,
        suggestions,
        level: issue.level,
        source: &doc.source.text,
        lines: index.lines(&doc.source.text, line, last_line),
        issue,
        hidden: None,
        document: doc,
    })
}

/// What hid an issue in `doc`, for people.
fn reason(why: &Suppression, doc: &Document) -> String {
    match why {
        Suppression::Directive { at } => format!(
            "off by the comment on line {}",
            doc.index().position(&doc.source.text, *at).line
        ),
        Suppression::Off { origin } => format!("off in {origin}"),
        Suppression::Accepted { origin } => format!("accepted in {origin}"),
        Suppression::Ignored { origin } => format!("ignored in {origin}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{Document, LineIndex, Position, Report, utf16_column};
    use crate::lint;
    use crate::policy::{Suppressed, Suppression};
    use crate::rules::{self, RuleIndex, RuleSet};
    use crate::scan::{Format, Options};
    use crate::source::Source;

    /// Markdown `source`, shown as `display`, with what `rules` find.
    fn document(rules: &RuleSet, display: &str, source: &str) -> Document {
        let linted = lint::document(rules, Format::Markdown, source, Options::default());
        Document::new(
            Source::new(display, None, Format::Markdown, source),
            linted.issues,
        )
    }

    #[test]
    fn numbered_gives_the_numbers_build_does() {
        let rules = RuleSet::compile(rules::builtin()).rules;
        // Out of order, so both sort them.
        let documents = [
            document(&rules, "b.md", "We utilize it.\n"),
            document(&rules, "a.md", "Utilize the the synergy.\n"),
        ];
        let numbered: Vec<(usize, &str, &str)> = super::numbered(&rules, &documents)
            .iter()
            .map(|n| {
                (
                    n.number,
                    n.document.source.display.as_str(),
                    n.issue.matched.as_str(),
                )
            })
            .collect();
        let built: Vec<(usize, &str, &str)> = super::build(&rules, &documents)
            .issues
            .iter()
            .map(|i| (i.number, i.file, i.matched))
            .collect();
        assert_eq!(numbered, built);
        assert_eq!(numbered.first().map(|n| n.1), Some("a.md"));
    }

    #[test]
    fn suppressed_issues_and_unknown_rules_number_the_same_both_ways() {
        let rules = RuleSet::compile(rules::builtin()).rules;
        let source = "We utilize the the synergy.\n";
        let mut issues =
            lint::document(&rules, Format::Markdown, source, Options::default()).issues;
        let hidden = issues.pop().unwrap();
        // Neither entry point numbers an issue whose rule isn't in `rules`.
        issues[0].rule = RuleIndex::new(rules.len());
        let mut document =
            Document::new(Source::new("a.md", None, Format::Markdown, source), issues);
        document.suppressed = vec![Suppressed {
            issue: hidden,
            why: Suppression::Off {
                origin: "config".into(),
            },
        }];
        let documents = [document];
        let numbered: Vec<(usize, &str, &str)> = super::numbered(&rules, &documents)
            .iter()
            .map(|n| {
                (
                    n.number,
                    n.document.source.display.as_str(),
                    n.issue.matched.as_str(),
                )
            })
            .collect();
        let report = super::build(&rules, &documents);
        let built: Vec<(usize, &str, &str)> = report
            .issues
            .iter()
            .map(|i| (i.number, i.file, i.matched))
            .collect();
        assert_eq!(numbered, built);
        assert_eq!(numbered.first().map(|n| n.0), Some(1));
        assert_eq!(report.suppressed.len(), 1);
    }

    #[test]
    fn issues_stay_under_their_own_document() {
        let rules = RuleSet::compile(rules::builtin()).rules;
        // A file, and standard input shown by the file's name.
        let documents = [
            document(&rules, "a.md", "We utilize it.\n"),
            document(&rules, "a.md", "Utilize the the synergy.\n"),
            document(&rules, "b.md", "Clean text.\n"),
        ];
        let mut report = super::build(&rules, &documents);
        let by_file = |report: &Report<'_>| -> Vec<(String, usize)> {
            report
                .by_file(&report.issues)
                .map(|(d, issues)| (d.source.display.clone(), issues.len()))
                .collect()
        };
        let expected = |counts: [usize; 3]| {
            ["a.md", "a.md", "b.md"]
                .map(str::to_owned)
                .into_iter()
                .zip(counts)
                .collect::<Vec<_>>()
        };
        assert_eq!(by_file(&report), expected([1, 3, 0]));
        // The issues are public, so a caller can reorder and filter them.
        report.issues.reverse();
        assert_eq!(by_file(&report), expected([1, 3, 0]));
        report.issues.retain(|i| i.rule.id == "default/repetition");
        assert_eq!(by_file(&report), expected([0, 1, 0]));
        assert!(report.suppressed.is_empty());
    }

    #[test]
    fn a_document_carries_its_line_index() {
        let src = "first\nnaïve test\n";
        let document = Document::new(Source::new("a.md", None, Format::Markdown, src), Vec::new());
        let at = |offset| {
            let Position { line, column } =
                document.index().position(&document.source.text, offset);
            (line, column)
        };
        assert_eq!(at(src.find("test").unwrap()), (2, 7));
    }

    #[test]
    fn positions_count_characters() {
        let src = "first\nnaïve test\n";
        let index = LineIndex::new(src);
        let at = |offset| {
            let Position { line, column } = index.position(src, offset);
            (line, column)
        };
        assert_eq!(at(0), (1, 1));
        assert_eq!(at(src.find("test").unwrap()), (2, 7));
        assert_eq!(at(src.len()), (3, 1));
    }

    #[test]
    fn lines_drop_their_endings() {
        let src = "one\r\ntwo\nthree";
        let index = LineIndex::new(src);
        assert_eq!(&src[index.lines(src, 1, 1)], "one");
        assert_eq!(&src[index.lines(src, 1, 2)], "one\r\ntwo");
        assert_eq!(&src[index.lines(src, 3, 3)], "three");
    }

    #[test]
    fn columns_count_utf16_units() {
        let src = "line\n𝒜 naïve x";
        let x = src.find('x').unwrap();
        // 𝒜 is two UTF-16 units; ï is one.
        assert_eq!(utf16_column(src, x), 10);
        assert_eq!(utf16_column(src, 0), 1);
    }
}
