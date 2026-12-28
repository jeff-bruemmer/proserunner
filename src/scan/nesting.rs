//! How deep a document nests, estimated before a parser reads it. Some
//! parsers call themselves for each level, and a deep enough document
//! overflows the stack, which ends the process: unlike a panic, nothing can
//! catch it. The same parsers take quadratic time or worse on a line of
//! markup that never closes.
//!
//! The estimate reads only what every format here shares, not any one
//! format: indentation, the markers that start a line, brackets, tags and
//! emphasis marks. No real document comes near the limit.

use std::collections::HashSet;

/// The most levels a document can nest.
pub(super) const MAX: usize = 256;

/// Whether `source` nests deeper than [`MAX`], or has a line that opens
/// more than that and never closes it.
pub(super) fn too_deep(source: &str) -> bool {
    // The indents of the lines the current one may be inside.
    let mut indents: Vec<usize> = Vec::new();
    // Every opener so far. One nests only inside others that differ from it,
    // so however they nest, they go no deeper than there are openers.
    let mut openers: HashSet<&str> = HashSet::new();
    let mut inline = Inline::default();
    source.lines().any(|line| {
        let text = line.trim_start();
        if text.is_empty() || starts_item(text) {
            inline.end_paragraph();
        }
        if text.is_empty() {
            return false;
        }
        openers.extend(opener(text));
        let indent = line.len() - text.len();
        while indents.pop_if(|i| *i >= indent).is_some() {}
        indents.push(indent);
        indents.len() + containers(text) + openers.len() > MAX || inline.line(text.as_bytes())
    })
}

/// Why a document that is [`too_deep`] isn't read.
pub(super) fn reason() -> String {
    format!("it opens more than {MAX} levels of markup")
}

/// What `text` opens without indentation, if it does: an Org headline or
/// AsciiDoc item (`***`), an AsciiDoc block (`====`), or an Org block
/// (`#+begin_quote`).
fn opener(text: &str) -> Option<&str> {
    const ORG_BLOCK: &str = "#+begin_";
    let word = text.split_whitespace().next()?;
    let org_block = word
        .get(..ORG_BLOCK.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(ORG_BLOCK));
    (org_block || ["*", ".", "=", "_"].iter().any(|mark| is_run(word, mark))).then_some(word)
}

/// Whether `text` starts a list item or an Org headline, which ends the
/// paragraph before it.
fn starts_item(text: &str) -> bool {
    text.split_whitespace()
        .next()
        .is_some_and(|word| matches!(word, "-" | "+") || is_run(word, "*"))
}

/// Whether `word` is `mark` over and over.
fn is_run(word: &str, mark: &str) -> bool {
    word.trim_start_matches(mark).is_empty()
}

/// How many quotes and list items start on a line, as three do in
/// `> - > text`.
fn containers(text: &str) -> usize {
    text.split_whitespace()
        .map_while(|word| {
            let quotes = word.bytes().all(|b| b == b'>');
            let number = word
                .strip_suffix(['.', ')'])
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            match word {
                _ if quotes => Some(word.len()),
                "-" | "*" | "+" => Some(1),
                _ if number => Some(1),
                _ => None,
            }
        })
        .sum()
}

/// What inline markup has open. Each kind is counted on its own, so that
/// closing one doesn't hide another left open.
#[derive(Default)]
struct Inline {
    brackets: Balance,
    tags: Balance,
    marks: Balance,
}

impl Inline {
    /// Forgets what a paragraph left open. Tags stay, since a JSX element
    /// can hold paragraphs.
    fn end_paragraph(&mut self) {
        self.brackets = Balance::default();
        self.marks = Balance::default();
    }

    /// Reads the paragraph's next line, and says whether it's too deep.
    fn line(&mut self, line: &[u8]) -> bool {
        for kind in [&mut self.brackets, &mut self.tags, &mut self.marks] {
            kind.start_line();
        }
        // Whether the byte before is a mark that opened something, so a mark
        // after it opens too, as both do in `*/text/*`.
        let mut opened = false;
        for (i, &b) in line.iter().enumerate() {
            let before = i.checked_sub(1).map(|i| line[i]);
            let after = line.get(i + 1).copied();
            let mut opens = false;
            match b {
                b'[' | b'{' => self.brackets.open(),
                b']' | b'}' => self.brackets.close(),
                b'<' if after == Some(b'/') => self.tags.close(),
                b'<' if after.is_some_and(starts_tag) => self.tags.open(),
                b'>' if before == Some(b'/') => self.tags.close(),
                // A run of one mark, such as `**` or a rule, counts once.
                _ if is_mark(b) && before == Some(b) => opens = opened,
                _ if is_mark(b) => {
                    let starts = before.is_none_or(|p| p.is_ascii_whitespace() || is_opening(p));
                    let ends = after.is_none_or(|a| !is_word(a));
                    if (starts || opened) && after.is_some_and(|a| !a.is_ascii_whitespace()) {
                        self.marks.open();
                        opens = true;
                    } else if !starts && ends {
                        self.marks.close();
                    }
                }
                _ => {}
            }
            opened = opens;
        }
        [&self.brackets, &self.tags, &self.marks]
            .iter()
            .any(|kind| kind.deepest > MAX)
    }
}

/// How many of one kind of markup are open.
#[derive(Default)]
struct Balance {
    open: usize,
    /// The most open since none were. What has closed since then nested.
    peak: usize,
    /// The fewest open on this line. What has opened since then, and is
    /// still open, may never close.
    low: usize,
    /// The most that nested, or that one line left open.
    deepest: usize,
}

impl Balance {
    fn start_line(&mut self) {
        self.low = self.open;
    }

    fn open(&mut self) {
        self.open += 1;
        self.peak = self.peak.max(self.open);
        self.deepest = self.deepest.max(self.open - self.low);
    }

    fn close(&mut self) {
        self.open = self.open.saturating_sub(1);
        self.low = self.low.min(self.open);
        self.deepest = self.deepest.max(self.peak - self.open);
        if self.open == 0 {
            self.peak = 0;
        }
    }
}

/// Whether `b` marks emphasis in a format this reads.
fn is_mark(b: u8) -> bool {
    matches!(b, b'*' | b'/' | b'_' | b'+' | b'=' | b'~')
}

/// Whether emphasis can start right after `b`, as it can after a space.
fn is_opening(b: u8) -> bool {
    matches!(b, b'(' | b'[' | b'{' | b'"' | b'\'' | b'-')
}

/// Whether `b` can come after the `<` of an opening tag. `<>` opens a JSX
/// fragment.
fn starts_tag(b: u8) -> bool {
    b.is_ascii_alphabetic() || !b.is_ascii() || matches!(b, b'_' | b'$' | b'>')
}

/// Whether `b` is part of a word. Every byte past ASCII counts as one.
fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || !b.is_ascii()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` levels of each kind of nesting.
    fn nested(n: usize) -> Vec<String> {
        let runs = |mark: &str, rest: &str| -> String {
            (4..n + 4).map(|i| mark.repeat(i) + rest).collect()
        };
        // Org reads only letters in a block's name.
        let org_blocks = (0..n).map(|i| format!("#+BEGIN_{}\n", "a".repeat(i + 1)));
        let around = |open: &str, close: &str| format!("{}a{}\n", open.repeat(n), close.repeat(n));
        vec![
            around("> ", ""),
            around("- ", ""),
            around("[fn::", "]"),
            around("a_{", "}"),
            around("<b>", "</b>"),
            around("<A>\n\n", "\n\n</A>"),
            around("<>\n\n", "\n\n</>"),
            around("*/", "/*"),
            around("*a /b ", ""),
            around("/a\n", " b/\n"),
            (0..n).map(|i| format!("{}- a\n", " ".repeat(i))).collect(),
            runs("*", " a\n"),
            runs(".", " a\n"),
            runs("=", "\n"),
            runs("*", "\n\n"),
            runs("_", "\n"),
            org_blocks.collect(),
        ]
    }

    #[test]
    fn deep_nesting_is_found_whatever_nests() {
        for source in nested(MAX * 2) {
            assert!(too_deep(&source), "{source:.60}");
        }
        for source in nested(MAX / 4) {
            assert!(!too_deep(&source), "{source:.60}");
        }
    }

    #[test]
    fn long_documents_that_dont_nest_pass() {
        for line in [
            "| *a* | /b/ | =c= | [[d][e]] | <br /> |\n",
            "cp /usr/local/bin/tool *.rs dir/ ~/out {a,b}\n",
            "let x: Vec<String> = f(*p, &[1, 2]);\n",
            "2026-12-28 GET /index.html\n",
            "src/\n",
            "- item\n  - inside\n",
            "1. *One* https://example.com/a/b\n",
            "** Topic\n",
            "====\nAn example.\n====\n",
            "#+begin_quote\nA quote.\n#+end_quote\n",
            "<Note>\n\nA note.<br />\n\n</Note>\n",
        ] {
            assert!(!too_deep(&line.repeat(MAX * 20)), "{line}");
        }
        for mark in ["*", "/", "=", "-", "_", "+"] {
            assert!(!too_deep(&mark.repeat(MAX * 20)), "{mark}");
        }
        assert!(!too_deep(&"*a* /b/ [c] <b>d</b> ".repeat(MAX * 20)));
    }

    #[test]
    fn marks_in_separate_items_dont_add_up() {
        for (opens, closes) in [
            ("** Topic\n", "- https://example.com/a\n"),
            ("- ~/out\n", "- src/\n"),
        ] {
            let source = opens.repeat(MAX * 2) + &closes.repeat(MAX * 2);
            assert!(!too_deep(&source), "{opens}{closes}");
        }
    }
}
