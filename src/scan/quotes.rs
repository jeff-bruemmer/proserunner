//! Masks quoted text, so dialogue and citations aren't checked. Like a
//! URL, a quotation becomes placeholders: no phrase matches across it, and
//! it reads as one hidden thing. One that ends a sentence is marked, so the
//! sentence around it still ends there.
//!
//! Curly double quotes always open a quote. A straight double quote opens
//! one only at the start of a word (`said "this`) and closes it only at the
//! end of one (`this" and`), so the inch mark in `5" wide` hides nothing.
//! Single quotes only count with whitespace or punctuation outside them,
//! so apostrophes (`it's`, `dogs'`) aren't mistaken for quotes.

use std::ops::Range;

use super::{Block, mask};
use crate::prose;

pub(super) fn mask(block: &mut Block) {
    let mut ranges = Vec::new();
    collect(&block.text, &mut ranges);
    for range in ranges {
        let ends_sentence = prose::ends_with_mark(&block.text[range.clone()]);
        mask::hide_one(block, range, ends_sentence);
    }
}

fn collect(text: &str, out: &mut Vec<Range<usize>>) {
    let mut closers = Closers {
        text,
        found: Vec::new(),
    };
    let mut at = 0;
    while let Some((start, c)) = next_mark(text, at) {
        let end = start + c.len_utf8();
        at = end;
        let (before, after) = around(text, start, end);
        let close = match c {
            '"' if opens(before, after) => '"',
            '\u{201C}' => '\u{201D}',
            '\'' if delimits(before) => '\'',
            '\u{2018}' if delimits(before) => '\u{2019}',
            _ => continue,
        };
        if let Some(j) = closers.next(close, end) {
            at = j + close.len_utf8();
            out.push(start..at);
        }
    }
}

/// The first quote mark at or after byte `from`, and where it is. Reads
/// bytes, and decodes only where a curly mark may start: with 0xE2.
fn next_mark(text: &str, from: usize) -> Option<(usize, char)> {
    let mut at = from;
    loop {
        at += text.as_bytes()[at..]
            .iter()
            .position(|b| matches!(b, b'"' | b'\'' | 0xE2))?;
        let c = text.get(at..)?.chars().next()?;
        if matches!(
            c,
            '"' | '\'' | '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}'
        ) {
            return Some((at, c));
        }
        at += c.len_utf8();
    }
}

/// The chars on each side of `start..end`.
fn around(text: &str, start: usize, end: usize) -> (Option<char>, Option<char>) {
    (
        text[..start].chars().next_back(),
        text[end..].chars().next(),
    )
}

/// Where each closing mark next is. Whether a char closes depends only on
/// where it is, so a search answers every later one that starts before
/// what it found, and one that found nothing answers all later ones: the
/// scan stays linear when quotes never close.
struct Closers<'text> {
    text: &'text str,
    /// Per mark: where the last search started, and what it found.
    found: Vec<(char, usize, Option<usize>)>,
}

impl Closers<'_> {
    /// The offset of the first `close` at or after `from` that closes.
    fn next(&mut self, close: char, from: usize) -> Option<usize> {
        let last = self.found.iter().position(|&(c, ..)| c == close);
        if let Some(&(_, start, found)) = last.map(|k| &self.found[k])
            && start <= from
            && found.is_none_or(|j| j >= from)
        {
            return found;
        }
        let mut at = from;
        let found = loop {
            let Some((j, c)) = next_mark(self.text, at) else {
                break None;
            };
            at = j + c.len_utf8();
            let (before, after) = around(self.text, j, at);
            if c == close
                && match close {
                    '"' => closes(before, after),
                    '\'' | '\u{2019}' => delimits(after),
                    _ => true,
                }
            {
                break Some(j);
            }
        };
        match last {
            Some(k) => self.found[k] = (close, from, found),
            None => self.found.push((close, from, found)),
        }
        found
    }
}

/// Whether a straight double quote between `before` and `after` can open a
/// quote: at the start of a word, after a space or an opening bracket.
fn opens(before: Option<char>, after: Option<char>) -> bool {
    // U+2014 em dash, U+2013 en dash.
    let start = before.is_none_or(|c| {
        c.is_whitespace() || matches!(c, '(' | '[' | '{' | '\u{2014}' | '\u{2013}')
    });
    start && after.is_some_and(|c| !c.is_whitespace())
}

/// Whether a straight double quote between `before` and `after` can close
/// a quote: at the end of a word.
fn closes(before: Option<char>, after: Option<char>) -> bool {
    let end = after.is_none_or(|c| {
        c.is_whitespace()
            || matches!(c, ',' | ';' | ':' | '.' | '!' | '?' | ')' | ']' | '}' | '\'')
            // U+2014 em dash, U+2013 en dash, U+2019 right single quote.
            || matches!(c, '\u{2014}' | '\u{2013}' | '\u{2019}')
    });
    end && before.is_some_and(|c| !c.is_whitespace())
}

/// Whether `c`, the char outside a single quote, lets it be a quote.
fn delimits(c: Option<char>) -> bool {
    match c {
        None => true,
        Some(c) => c.is_whitespace() || matches!(c, ',' | ';' | ':' | '.' | '!' | '?' | '(' | ')'),
    }
}

#[cfg(test)]
mod tests {
    use super::collect;

    fn quoted(text: &str) -> Vec<&str> {
        let mut out = Vec::new();
        collect(text, &mut out);
        out.into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn double_quotes() {
        assert_eq!(
            quoted(r#"He said "very unique" twice."#),
            [r#""very unique""#]
        );
        assert_eq!(quoted("He said “very unique” twice."), ["“very unique”"]);
    }

    #[test]
    fn single_quotes_need_delimiters() {
        assert_eq!(quoted("It's the dogs' bowl."), Vec::<&str>::new());
        assert_eq!(
            quoted("She said 'hello there' and 'bye'."),
            ["'hello there'", "'bye'"]
        );
        assert_eq!(quoted("A ‘curly’ one."), ["‘curly’"]);
    }

    #[test]
    fn apostrophes_dont_close_single_quotes() {
        assert_eq!(
            quoted("She said 'it's a thing' loudly."),
            ["'it's a thing'"]
        );
        assert_eq!(
            quoted("She said ‘it’s a thing’ loudly."),
            ["‘it’s a thing’"]
        );
        assert_eq!(quoted("She said 'it's a thing."), Vec::<&str>::new());
    }

    #[test]
    fn multibyte_neighbors_dont_move_a_quote() {
        // The euro sign starts with the same byte as a curly quote.
        assert_eq!(quoted("Pay €5 — “très cher” — now."), ["“très cher”"]);
        assert_eq!(quoted("(\"é\")—\"€\"—é"), ["\"é\"", "\"€\""]);
    }

    #[test]
    fn unclosed_quotes_mask_nothing() {
        assert_eq!(quoted(r#"A 5" screen."#), Vec::<&str>::new());
    }

    #[test]
    fn straight_quotes_open_and_close_at_word_edges() {
        assert_eq!(
            quoted(r#"The board is 5" wide, perhaps. Then "quoted"."#),
            [r#""quoted""#]
        );
        assert_eq!(quoted(r#"A 5" and a 6" screen."#), Vec::<&str>::new());
        assert_eq!(
            quoted(r#""Hello," she said (" quietly ")."#),
            [r#""Hello,""#]
        );
        assert_eq!(quoted(r#"("a" or "b")"#), [r#""a""#, r#""b""#]);
    }
}
