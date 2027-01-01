//! A comment as lines of text: without its markers, the `*` down its side
//! and the indentation its lines share.

use std::mem;
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

use super::docs;
use super::{Dialect, Grammar};
use crate::scan::decoded::whitespace;
use crate::scan::piece::Piece;
use crate::scan::text;

/// How far code is indented, in Markdown.
const CODE_INDENT: usize = 4;

/// A line of a comment's text, without its markers.
impl<'src> Piece<'src> {
    pub(super) fn is_blank(self) -> bool {
        self.text.trim().is_empty()
    }

    /// Whether it's a rule, such as `=====`, that sets off a section. In
    /// Markdown it would make a heading of the text above it. `~~~` is a
    /// code fence, but a longer line of `~` is a rule.
    pub(super) fn is_banner(self) -> bool {
        let text = self.text.trim();
        text.len() >= 3
            && text != "~~~"
            && text
                .chars()
                .next()
                .is_some_and(|first| "=-*~_#+".contains(first) && text.chars().all(|c| c == first))
    }

    /// The `` ``` `` or `~~~` that starts a code block here, if one does.
    pub(super) fn fence(self) -> Option<&'src str> {
        text::fence(self.text)
    }

    /// The fence that starts a code block after the markers of a list item,
    /// and how far the item's text is indented.
    pub(super) fn item_fence(self) -> Option<(&'src str, usize)> {
        let markers = LIST_MARKERS.as_ref()?.find(self.text)?;
        let fence = text::fence(&self.text[markers.end()..])?;
        Some((fence, markers.end()))
    }

    /// The code that a fence on this line starts, if one does.
    pub(super) fn opens_fence(self) -> Option<Code<'src>> {
        let indent = if self.is_indented() { CODE_INDENT } else { 0 };
        self.fence()
            .map(|fence| (fence, indent))
            .or_else(|| self.item_fence())
            .map(|(fence, indent)| Code::Fence(fence, indent))
    }

    /// Whether it ends the code block that `fence` started.
    pub(super) fn closes(self, fence: &str) -> bool {
        let text = self.text.trim();
        text.starts_with(fence) && text.chars().all(|c| fence.starts_with(c))
    }

    pub(super) fn is_doctest(self) -> bool {
        self.text
            .trim_start()
            .strip_prefix(">>>")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    }

    pub(super) fn indent(self) -> usize {
        indent(self.text)
    }

    /// Whether it's indented enough to be code after a blank line.
    pub(super) fn is_indented(self) -> bool {
        self.indent() >= CODE_INDENT || self.text.starts_with('\t')
    }

    pub(super) fn unindented(self) -> Self {
        self.skip(self.indent())
    }
}

/// The length of the spaces and tabs `text` starts with.
pub(super) fn indent(text: &str) -> usize {
    text.len() - text.trim_start_matches([' ', '\t']).len()
}

/// A comment, or line comments that read as one.
pub(super) struct Comment<'src> {
    /// Where it is in the source, markers and all.
    pub(super) span: Range<usize>,
    /// The marker of a line comment, such as `///`. `None` for the others,
    /// which don't join.
    pub(super) marker: Option<&'src str>,
    /// What its documentation is written in. `None` for a comment that isn't
    /// documentation, which is the only kind that holds directives: one in
    /// documentation is an example.
    pub(super) dialect: Option<Dialect>,
    pub(super) lines: Vec<Piece<'src>>,
}

/// The comment `text` at `at`, in `grammar`'s language. `None` for a `#!`
/// line, which is for the system.
pub(super) fn comment<'src>(
    text: &'src str,
    at: usize,
    grammar: &Grammar,
) -> Option<Comment<'src>> {
    let span = at..at + text.len();
    let starts = |markers: &[&str]| markers.iter().any(|marker| text.starts_with(marker));
    let is_doc = starts(grammar.doc) && !starts(grammar.not_doc);
    let dialect = is_doc.then_some(grammar.dialect);
    if let Some(inner) = text.strip_prefix("/*") {
        let inner = inner.strip_suffix("*/").unwrap_or(inner);
        // `/**` and `/*!` start documentation, and `**/` can end it.
        let body = inner.trim_start_matches(['*', '!']);
        let start = at + "/*".len() + (inner.len() - body.len());
        let body = body.trim_end_matches('*');
        return Some(Comment {
            span,
            marker: None,
            dialect,
            lines: without_indent(without_stars(lines(body, start)), 1),
        });
    }
    if at == 0 && text.starts_with("#!") {
        return None;
    }
    let rest = text.strip_prefix(grammar.line)?;
    // `///`, `//!`, `;;` and `##`.
    let last = grammar.line.chars().next_back()?;
    let rest = rest.trim_start_matches([last, '!']);
    let marker = text.len() - rest.len();
    Some(Comment {
        span,
        marker: text.get(..marker),
        dialect,
        lines: lines(rest, at + marker),
    })
}

/// The docstring `text` at `at`, a string literal. Its escapes stay as
/// written: Markdown reads `\"` as `"` too.
pub(super) fn docstring<'src>(
    text: &'src str,
    at: usize,
    grammar: &Grammar,
) -> Option<Comment<'src>> {
    let open = text.find(['"', '\''])?;
    let quote = &text[open..=open];
    let triple = quote.repeat(3);
    let quotes = if text[open..].starts_with(&triple) {
        triple.as_str()
    } else {
        quote
    };
    let start = open + quotes.len();
    let body = text.get(start..)?;
    let body = body.strip_suffix(quotes).unwrap_or(body);
    let lines = without_indent(lines(body, at + start), 1);
    Some(Comment {
        span: at..at + text.len(),
        marker: None,
        dialect: Some(grammar.dialect),
        lines: match grammar.dialect {
            Dialect::Doctest => docs::without_body_indent(lines),
            _ => lines,
        },
    })
}

fn lines(text: &str, at: usize) -> Vec<Piece<'_>> {
    let mut start = at;
    text.split('\n')
        .map(|line| {
            let at = start;
            start += line.len() + 1;
            Piece {
                at,
                text: line.trim_end(),
            }
        })
        .collect()
}

/// `lines` without the `*` down their side, when every line after the first
/// has one. Otherwise a `*` starts a list item.
fn without_stars(lines: Vec<Piece<'_>>) -> Vec<Piece<'_>> {
    let starred = |l: &Piece<'_>| l.is_blank() || l.text.trim_start().starts_with('*');
    if !lines.iter().skip(1).all(starred) {
        return lines;
    }
    lines
        .into_iter()
        .enumerate()
        .map(|(i, l)| {
            if i == 0 || l.is_blank() {
                l
            } else {
                l.skip(whitespace(l.text) + 1)
            }
        })
        .collect()
}

/// `lines` without the indentation they share, so that what's left of it
/// means what it does in Markdown. A tab isn't shared with a space: gofmt
/// writes `// Text` and `//\tcode`. The first `opening` lines start after a
/// marker, not at a line's start, and lose all of theirs.
fn without_indent(lines: Vec<Piece<'_>>, opening: usize) -> Vec<Piece<'_>> {
    let shared = lines
        .iter()
        .skip(opening)
        .filter(|l| !l.is_blank())
        .map(|l| &l.text[..l.indent()])
        .reduce(shared_start)
        .map_or(0, str::len);
    lines
        .into_iter()
        .enumerate()
        .map(|(i, l)| {
            let indent = if i < opening { l.indent() } else { shared };
            l.skip(indent.min(l.indent()))
        })
        .collect()
}

/// What two runs of spaces and tabs both start with.
fn shared_start<'a>(a: &'a str, b: &str) -> &'a str {
    let len = a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count();
    &a[..len]
}

/// `comments` with line comments that read on from each other as one: on
/// lines next to each other, in the same column, with the same marker.
pub(super) fn joined<'src>(source: &'src str, comments: Vec<Comment<'src>>) -> Vec<Comment<'src>> {
    let column = |at: usize| at - source[..at].rfind('\n').map_or(0, |i| i + 1);
    let mut out: Vec<Comment<'src>> = Vec::new();
    for comment in comments {
        if let Some(last) = out.last_mut()
            && last.marker.is_some()
            && last.marker == comment.marker
            && source
                .get(last.span.end..comment.span.start)
                .is_some_and(|gap| gap.trim().is_empty() && gap.matches('\n').count() == 1)
            && column(last.span.start) == column(comment.span.start)
        {
            last.lines.extend(comment.lines);
            last.span.end = comment.span.end;
        } else {
            out.push(comment);
        }
    }
    for comment in out.iter_mut().filter(|c| c.marker.is_some()) {
        comment.lines = without_indent(mem::take(&mut comment.lines), 0);
    }
    out
}

/// The markers of the list items that start on a line: `- `, or `1. - `.
/// After more than four spaces, an item's text is code.
static LIST_MARKERS: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\s*(?:(?:[-*+]|[0-9]{1,9}[.)]) {1,4})+").ok());

/// Code in a comment, and what ends it.
#[derive(Clone, Copy)]
pub(super) enum Code<'src> {
    /// In the source's own fence. It can end early, at a line indented less
    /// than this: a fence in a list item ends with the item, and one that's
    /// indented as code is, with the indentation.
    Fence(&'src str, usize),
    /// After `@example`, up to the next tag.
    Example,
    /// After `>>>`, up to a blank line.
    Doctest,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pattern_compiles() {
        assert!(LIST_MARKERS.is_some());
    }
}
