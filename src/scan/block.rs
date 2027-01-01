//! Blocks: the prose of a document, each with its scope and a map from
//! its matching view back to the source.

use std::fmt::{self, Display, Formatter};
use std::ops::Range;

use serde::Deserialize;

use super::code::is_line_marker;
use super::offset_map::OffsetMap;
use super::{Directive, Format};

/// Where in a document a rule applies. A rule with no scope applies to all
/// prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Scope {
    /// Paragraphs, footnotes and captions.
    Paragraph,
    /// Headings and titles.
    Heading,
    /// List items.
    List,
    /// Table cells.
    Table,
    /// Quoted blocks, such as Markdown's `>` lines.
    Blockquote,
    /// Code blocks, when checked (`--code-blocks`).
    Code,
}

impl Scope {
    /// As written in rule files.
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Paragraph => "paragraph",
            Scope::Heading => "heading",
            Scope::List => "list",
            Scope::Table => "table",
            Scope::Blockquote => "blockquote",
            Scope::Code => "code",
        }
    }
}

impl Display for Scope {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

/// A run of prose: its matching view, and a map from the view back to
/// the source.
#[derive(Debug, Clone)]
pub struct Block {
    pub(crate) kind: Scope,
    pub(crate) level: Option<u8>,
    pub(crate) text: String,
    /// The source offset of each byte of `text`.
    pub(super) map: OffsetMap,
    /// The bytes of `text` that each link shows, without the whitespace
    /// around them. A link that shows text in other blocks too isn't here.
    pub(crate) links: Vec<Range<usize>>,
}

impl Block {
    /// The scope it's in.
    pub fn kind(&self) -> Scope {
        self.kind
    }

    /// A heading's level: 0 for a document's title, 1 for its outermost
    /// sections, 2 inside those, and so on. `None` for anything else.
    pub fn level(&self) -> Option<u8> {
        self.level
    }

    /// The matching view.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The source bytes behind view bytes `range`, widened to whole
    /// characters of `source`. A view byte can stand for part of a
    /// character: masking turns a quoted `é` into two placeholders, one
    /// for each of its bytes.
    pub fn source_range(&self, source: &str, range: Range<usize>) -> Range<usize> {
        let start = self.source_offset(range.start);
        let end = match range.end.checked_sub(1).and_then(|i| self.map.get(i)) {
            Some(last) if range.end > range.start => last + 1,
            _ => start,
        };
        let start = char_start(source, start);
        start..char_end(source, end).max(start)
    }

    /// The source offset of view byte `i`.
    pub fn source_offset(&self, i: usize) -> usize {
        self.map.get(i).unwrap_or(0)
    }

    /// Whether nothing shows in `source` between view bytes `before` and
    /// `after`: only whitespace, emphasis and quote markers, and what
    /// starts a line of a comment, such as `//` and `;;`.
    pub(crate) fn reads_on(&self, source: &str, before: usize, after: usize) -> bool {
        let gap = self.source_offset(before) + 1..self.source_offset(after);
        source
            .get(gap)
            .unwrap_or("")
            .split('\n')
            .enumerate()
            .all(|(i, line)| {
                let line = if i == 0 {
                    line
                } else {
                    line.trim_start().trim_start_matches(is_line_marker)
                };
                line.chars()
                    .all(|c| c.is_whitespace() || matches!(c, '*' | '_' | '~' | '>'))
            })
    }
}

/// Takes the link at source `span` out of `blocks` when more than one of
/// them has text in it: what each shows isn't the whole of the link's text.
pub(super) fn drop_split_link(blocks: &mut [Block], span: &Range<usize>) {
    let is_part = |b: &&Block| {
        let last = b.text.len().saturating_sub(1);
        b.source_offset(0) < span.end && b.source_offset(last) >= span.start
    };
    if blocks.iter().filter(is_part).nth(1).is_none() {
        return;
    }
    for block in blocks {
        let map = &block.map;
        block
            .links
            .retain(|shown| !map.get(shown.start).is_some_and(|at| span.contains(&at)));
    }
}

/// A link that ended in a block still being read.
#[derive(Debug)]
pub(super) struct EndedLink {
    /// The index of the first block that can have text of it.
    pub first_block: usize,
    /// Its bytes in the source.
    pub span: Range<usize>,
}

/// Takes the split links among `ended` out of `blocks`. Whether a link is
/// split isn't known until the block it ended in is one of `blocks`.
pub(super) fn drop_split_links(blocks: &mut [Block], ended: Vec<EndedLink>) {
    for link in ended {
        drop_split_link(&mut blocks[link.first_block..], &link.span);
    }
}

/// The start of the character that byte `i` of `s` is in.
fn char_start(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The end of the character that byte `i - 1` of `s` is in.
fn char_end(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// What a scanner finds in a document.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct Scanned {
    /// A block per paragraph, heading, list item, table cell and the like.
    pub blocks: Vec<Block>,
    /// Inline control directives, in source order.
    pub directives: Vec<Directive>,
    /// What kept the document from being read as its format, if anything.
    pub problem: Option<Problem>,
}

/// What kept a document from being read as its format.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Problem {
    /// It was read as another format, which may find other prose.
    ReadAs {
        /// The format it was read as.
        format: Format,
        /// Why not its own.
        why: String,
    },
    /// It wasn't read, so there are no blocks and no directives.
    Unread {
        /// Why not.
        why: String,
    },
}

impl Scanned {
    /// A document read as its format; see the fields for each part.
    pub fn new(blocks: Vec<Block>, directives: Vec<Directive>) -> Self {
        Scanned {
            blocks,
            directives,
            problem: None,
        }
    }

    /// A document that couldn't be read.
    pub(super) fn unread(why: String) -> Self {
        Scanned {
            problem: Some(Problem::Unread { why }),
            ..Scanned::default()
        }
    }

    /// The same blocks for the source that `outer` maps their own source
    /// to: for a scan of text put together from pieces of a document.
    /// Directives stay behind, since the document has its own.
    pub(super) fn into_blocks_through(self, outer: &OffsetMap) -> Vec<Block> {
        let mut blocks = self.blocks;
        for block in &mut blocks {
            block.map = block.map.through(outer);
        }
        blocks
    }

    /// Moves every offset `by` bytes on, for a scan of text that starts
    /// that far into the source.
    pub(super) fn shift(&mut self, by: usize) {
        for block in &mut self.blocks {
            block.map.shift(by);
        }
        for d in &mut self.directives {
            d.end += by;
            d.action.at += by;
            for id in &mut d.ids {
                id.at += by;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::scan::{Format, Options, scan};

    #[test]
    fn ranges_cover_whole_characters() {
        // Masking turns each byte of a quoted `é` into a placeholder.
        let src = "He said \"naïve café\" and left.";
        let block = &scan(Format::Text, src, Options::default()).blocks[0];
        for (i, c) in block.text.char_indices() {
            let r = block.source_range(src, i..i + c.len_utf8());
            assert!(src.get(r.clone()).is_some(), "{r:?}");
        }
        let i = src.find('ï').unwrap();
        assert_eq!(block.source_range(src, i..i + 1), i..i + 2);
    }
}
