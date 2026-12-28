//! How deep a document nests, estimated before a parser reads it. Some
//! parsers call themselves for each level, and a deep enough document
//! overflows the stack, which ends the process: unlike a panic, nothing can
//! catch it. The same parsers take quadratic time or worse on a line of
//! markup that never closes.
//!
//! The estimate reads only what every format here shares, not any one
//! format: indentation, the markers that start a line, brackets, tags and
//! emphasis marks. No real document comes near the limit.

/// The most levels a document can nest.
pub(super) const MAX: usize = 256;

/// Whether `source` nests deeper than [`MAX`], or has a line that opens
/// more than that and never closes it.
pub(super) fn too_deep(source: &str) -> bool {
    // The indents of the lines the current one may be inside.
    let mut indents: Vec<usize> = Vec::new();
    let mut inline = Inline::default();
    source.lines().any(|line| {
        let text = line.trim_start();
        if text.is_empty() {
            inline = Inline::default();
            return false;
        }
        let indent = line.len() - text.len();
        while indents.pop_if(|i| *i >= indent).is_some() {}
        indents.push(indent);
        indents.len() + containers(text) > MAX || inline.line(text.as_bytes())
    })
}

/// Why a document that is [`too_deep`] isn't read.
pub(super) fn reason() -> String {
    format!("it opens more than {MAX} levels of markup")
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

/// What a paragraph's inline markup has open. Each kind is counted on its
/// own, so that closing one doesn't hide another left open.
#[derive(Default)]
struct Inline {
    brackets: Balance,
    tags: Balance,
    marks: Balance,
}

impl Inline {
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
                b'<' if after.is_some_and(|a| a.is_ascii_alphabetic()) => self.tags.open(),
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

/// Whether `b` is part of a word. Every byte past ASCII counts as one.
fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || !b.is_ascii()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` levels of each kind of nesting.
    fn nested(n: usize) -> Vec<String> {
        let around = |open: &str, close: &str| format!("{}a{}\n", open.repeat(n), close.repeat(n));
        vec![
            around("> ", ""),
            around("- ", ""),
            around("[fn::", "]"),
            around("a_{", "}"),
            around("<b>", "</b>"),
            around("*/", "/*"),
            around("*a /b ", ""),
            around("/a\n", " b/\n"),
            (0..n).map(|i| format!("{}- a\n", " ".repeat(i))).collect(),
        ]
    }

    #[test]
    fn deep_nesting_is_found_whatever_nests() {
        for source in nested(MAX * 2) {
            assert!(too_deep(&source), "{}", &source[..60]);
        }
        for source in nested(MAX / 4) {
            assert!(!too_deep(&source), "{}", &source[..60]);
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
        ] {
            assert!(!too_deep(&line.repeat(MAX * 20)), "{line}");
        }
        for mark in ["*", "/", "=", "-", "_", "+"] {
            assert!(!too_deep(&mark.repeat(MAX * 20)), "{mark}");
        }
        assert!(!too_deep(&"*a* /b/ [c] <b>d</b> ".repeat(MAX * 20)));
    }
}
