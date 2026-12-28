//! Builds a block's matching view and its map back to the source.

use std::ops::Range;

use super::offset_map::OffsetMap;
use super::{Block, Scope};

/// Stands in for masked inline content such as code spans and HTML. It's
/// neither a word character nor whitespace, so a phrase never matches
/// across it and a word next to it still ends on a boundary.
pub(crate) const PLACEHOLDER: char = '\u{1A}';

/// Ends a run of placeholders whose hidden text ended a sentence, such as
/// the quotation in `"Stop." Then`.
pub(crate) const HIDDEN_END: char = '\u{19}';

/// Whether `c` stands in for hidden text.
pub(crate) fn is_hidden(c: char) -> bool {
    matches!(c, PLACEHOLDER | HIDDEN_END)
}

/// Whether `text` holds more than whitespace and hidden text.
pub(crate) fn has_prose(text: &str) -> bool {
    text.chars().any(|c| !c.is_whitespace() && !is_hidden(c))
}

/// The characters of `text`, with each run of hidden ones as a single
/// placeholder. A URL or a quotation is a placeholder per byte in a block,
/// to keep its offsets, but it's one thing hidden.
pub(crate) fn one_placeholder_each(text: &str) -> impl Iterator<Item = char> {
    let mut after_hidden = false;
    text.chars().filter_map(move |c| {
        let hidden = is_hidden(c);
        let repeat = hidden && after_hidden;
        after_hidden = hidden;
        (!repeat).then_some(if hidden { PLACEHOLDER } else { c })
    })
}

pub(super) struct ViewBuilder {
    kind: Scope,
    level: Option<u8>,
    text: String,
    map: OffsetMap,
    /// Source offset of whitespace seen since the last character.
    pending_space: Option<usize>,
}

impl ViewBuilder {
    /// A block of `kind`; `level` is a heading's level.
    pub(crate) fn new(kind: Scope, level: Option<u8>) -> Self {
        ViewBuilder {
            kind,
            level,
            text: String::new(),
            map: OffsetMap::default(),
            pending_space: None,
        }
    }

    /// Appends source text that starts at source offset `at`, collapsing
    /// whitespace.
    pub(crate) fn push_source(&mut self, text: &str, at: usize) {
        let bytes = text.as_bytes();
        // Where the run being read starts. A single space inside it stays
        // in it: it's the same in the view as in the source.
        let (mut start, mut i) = (0, 0);
        while let Some(&b) = bytes.get(i) {
            let (white, len) = if b.is_ascii() {
                (matches!(b, b' ' | b'\t'..=b'\r'), 1)
            } else {
                let c = text[i..].chars().next().unwrap_or(' ');
                (c.is_whitespace(), c.len_utf8())
            };
            let inside =
                b == b' ' && i > start && bytes.get(i + 1).is_some_and(u8::is_ascii_graphic);
            if white && !inside {
                self.push_run(&text[start..i], at + start);
                self.space(at + i);
                start = i + len;
            }
            i += len;
        }
        self.push_run(&text[start..], at + start);
    }

    /// Appends text that stands for the source bytes `source` without
    /// being them, such as an escape or an entity. Its bytes map to the
    /// start of `source`. When its last character has more than one byte,
    /// the last maps to the end, so a span over the text covers all of
    /// `source`; a one-byte `&` for `&amp;` can only point at its start.
    pub(crate) fn push_rewritten(&mut self, text: &str, source: Range<usize>) {
        for c in text.chars() {
            if c.is_whitespace() {
                self.space(source.start);
            } else {
                self.flush_space();
                self.push_char(c, source.start);
            }
        }
        let last = text.trim_end().chars().next_back();
        if last.is_some_and(|c| c.len_utf8() > 1) && source.end > source.start {
            self.map.set_last(source.end - 1);
        }
    }

    /// A line break or other gap that reads as a space.
    pub(crate) fn space(&mut self, at: usize) {
        if self.pending_space.is_none() {
            self.pending_space = Some(at);
        }
    }

    pub(crate) fn placeholder(&mut self, at: usize) {
        self.flush_space();
        self.push_char(PLACEHOLDER, at);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The finished block, or `None` if it holds no prose.
    pub(crate) fn finish(self) -> Option<Block> {
        has_prose(&self.text).then_some(Block {
            kind: self.kind,
            level: self.level,
            text: self.text,
            map: self.map,
        })
    }

    fn flush_space(&mut self) {
        if let Some(at) = self.pending_space.take()
            && !self.text.is_empty()
        {
            self.text.push(' ');
            self.map.extend(at, 1);
        }
    }

    /// Appends `run`, which has no whitespace and is the source at `at`.
    fn push_run(&mut self, run: &str, at: usize) {
        if run.is_empty() {
            return;
        }
        self.flush_space();
        self.text.push_str(run);
        self.map.extend(at, run.len());
    }

    /// Appends a character whose bytes all stand for source byte `at`.
    fn push_char(&mut self, c: char, at: usize) {
        self.text.push(c);
        for _ in 0..c.len_utf8() {
            self.map.extend(at, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapses_whitespace_and_maps_back() {
        let src = "in  order\n   to";
        let mut v = ViewBuilder::new(Scope::Paragraph, None);
        v.push_source(src, 0);
        let b = v.finish().unwrap();
        assert_eq!(b.text, "in order to");
        assert_eq!(&src[b.source_range(src, 0..11)], src);
        assert_eq!(&src[b.source_range(src, 3..8)], "order");
        assert_eq!(&src[b.source_range(src, 9..11)], "to");
    }

    #[test]
    fn multibyte_chars_map_exactly() {
        let src = "naïve café";
        let mut v = ViewBuilder::new(Scope::Paragraph, None);
        v.push_source(src, 0);
        let b = v.finish().unwrap();
        let start = b.text.find("café").unwrap();
        assert_eq!(&src[b.source_range(src, start..b.text.len())], "café");
    }

    #[test]
    fn each_whitespace_reads_as_one_space() {
        let src = "a b\tc \u{a0}d\u{2003}é f  \u{1}g";
        let mut v = ViewBuilder::new(Scope::Paragraph, None);
        v.push_source(src, 0);
        let b = v.finish().unwrap();
        assert_eq!(b.text, "a b c d é f \u{1}g");
        for c in ["a", "b", "c", "d", "é", "f", "g"] {
            let at = b.text.find(c).unwrap();
            assert_eq!(&src[b.source_range(src, at..at + c.len())], c);
        }
    }

    #[test]
    fn leading_and_trailing_space_is_dropped() {
        let mut v = ViewBuilder::new(Scope::Paragraph, None);
        v.push_source("  a  ", 0);
        assert_eq!(v.finish().unwrap().text, "a");
    }

    #[test]
    fn placeholder_only_blocks_are_empty() {
        let mut v = ViewBuilder::new(Scope::Paragraph, None);
        v.placeholder(0);
        assert!(v.finish().is_none());
    }
}
