//! Turns a document into prose blocks.
//!
//! Each block is a *view*: its prose with markup removed, masked content
//! (inline code, HTML, quoted text by default) replaced, and every run of
//! whitespace collapsed to one space. A byte map leads from the view back
//! to the source, so matching never needs to know about markup and every
//! issue still points at exact source bytes.
//!
//! Scanners also collect inline control directives from comments, which
//! `policy` applies after matching.

use std::borrow::Cow;

use crate::contain;

mod asciidoc;
mod block;
mod code;
mod control;
mod decoded;
mod format;
mod front_matter;
mod html;
mod markdown;
mod mask;
mod mdx;
mod nesting;
mod offset_map;
mod org;
mod piece;
mod quotes;
mod text;
mod typst;
mod view;

pub use block::{Block, Problem, Scanned, Scope};
pub use code::Language;
pub(crate) use code::is_line_marker;
pub(crate) use control::Control;
pub use control::{ControlError, Directive, Word};
pub use format::Format;
pub use mask::Mask;
pub use view::ViewBuilder;
pub(crate) use view::{HIDDEN_END, PLACEHOLDER, has_prose, is_hidden, one_placeholder_each};

/// What a scan hides from the rules besides markup, and which front
/// matter it reads. By default, quoted text and code blocks are hidden,
/// and the strings under the keys in [`FRONT_MATTER`] are prose.
// Scanners hold this as `Options<'src>`: both it and the source are shared
// borrows, so one lifetime covers the two.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Options<'config> {
    /// Check quoted text too. By default it's masked.
    pub quoted_text: bool,
    /// Check code blocks too. By default they're skipped.
    pub code_blocks: bool,
    /// Config `mask` patterns.
    pub mask: Option<&'config Mask>,
    /// The front matter keys whose strings are prose, as dotted paths from
    /// the top level, such as `params.summary`. Empty reads no front
    /// matter.
    pub front_matter: &'config [Cow<'static, str>],
}

impl Default for Options<'_> {
    fn default() -> Self {
        Options {
            quoted_text: false,
            code_blocks: false,
            mask: None,
            front_matter: FRONT_MATTER,
        }
    }
}

/// The front matter keys whose strings are prose by default.
pub const FRONT_MATTER: &[Cow<'static, str>] = &[
    Cow::Borrowed("title"),
    Cow::Borrowed("subtitle"),
    Cow::Borrowed("description"),
    Cow::Borrowed("summary"),
    Cow::Borrowed("abstract"),
    Cow::Borrowed("excerpt"),
];

/// A byte order mark. Scanners never see one; offsets still count it.
pub const BOM: &str = "\u{FEFF}";

/// The prose blocks and directives of `source`. A document its parser fails
/// on has none, and [`Scanned::problem`] says why.
#[must_use]
pub fn scan(format: Format, source: &str, options: Options<'_>) -> Scanned {
    let body = source.strip_prefix(BOM).unwrap_or(source);
    let mut scanned = contained(|| format.scan(body, options));
    if body.len() < source.len() {
        scanned.shift(BOM.len());
    }
    hide(&mut scanned, options);
    scanned
}

/// What `scan` finds, or a document that wasn't read when it panics. A fuzz
/// target must see the panic, so nothing is caught there.
fn contained(scan: impl FnOnce() -> Scanned) -> Scanned {
    if cfg!(fuzzing) {
        return scan();
    }
    contain::catch(scan).unwrap_or_else(Scanned::unread)
}

/// Hides what no rule should see in what a scanner found: URLs, what the
/// config's `mask` matches, and quoted text.
pub(crate) fn hide(scanned: &mut Scanned, options: Options<'_>) {
    // Three passes, not one loop doing all three: fused, the lint benches
    // ran 3% slower.
    scanned.blocks.iter_mut().for_each(mask::urls);
    if let Some(mask) = options.mask {
        scanned.blocks.iter_mut().for_each(|b| mask.apply(b));
    }
    if !options.quoted_text {
        scanned.blocks.iter_mut().for_each(quotes::mask);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn texts(blocks: &[Block]) -> Vec<&str> {
        blocks.iter().map(|b| b.text.as_str()).collect()
    }

    pub(crate) fn levels(blocks: &[Block]) -> Vec<(&str, Option<u8>)> {
        blocks.iter().map(|b| (b.text.as_str(), b.level)).collect()
    }

    /// The text each link shows.
    pub(crate) fn links(blocks: &[Block]) -> Vec<&str> {
        blocks
            .iter()
            .flat_map(|b| b.links.iter().map(|r| &b.text[r.clone()]))
            .collect()
    }

    #[test]
    fn a_byte_order_mark_is_skipped_but_counted() {
        let src = "\u{FEFF}* Head\n\nText.\n";
        let scanned = scan(Format::Org, src, Options::default());
        assert_eq!(texts(&scanned.blocks), ["Head", "Text."]);
        let head = &scanned.blocks[0];
        assert_eq!(head.kind, Scope::Heading);
        assert_eq!(&src[head.source_range(src, 0..4)], "Head");
    }

    #[test]
    fn front_matter_after_a_byte_order_mark() {
        let src = "\u{FEFF}---\ntitle: A title\n---\n";
        let scanned = scan(Format::Markdown, src, Options::default());
        let title = &scanned.blocks[0];
        assert_eq!(levels(&scanned.blocks), [("A title", Some(0))]);
        assert_eq!(&src[title.source_range(src, 0..7)], "A title");
    }

    #[test]
    fn quoted_text_is_masked_by_default() {
        let blocks = scan(
            Format::Text,
            "She said \"obviously wrong\" and left.",
            Options::default(),
        )
        .blocks;
        let hidden = PLACEHOLDER.to_string().repeat("\"obviously wrong\"".len());
        assert_eq!(texts(&blocks), [format!("She said {hidden} and left.")]);
        let blocks = scan(
            Format::Text,
            "She said \"obviously wrong\" and left.",
            Options {
                quoted_text: true,
                ..Options::default()
            },
        )
        .blocks;
        assert_eq!(texts(&blocks), ["She said \"obviously wrong\" and left."]);
    }

    #[test]
    fn a_scanner_that_panics_leaves_the_document_unread() {
        let scanned = contained(|| panic!("bad index"));
        assert!(scanned.blocks.is_empty());
        assert_eq!(
            scanned.problem,
            Some(Problem::Unread {
                why: "its parser failed (bad index)".into()
            })
        );
    }

    #[test]
    fn deep_nesting_is_not_read_or_read_as_markdown() {
        let deep = |open: &str, close: &str| {
            let n = nesting::MAX * 40;
            format!("{}We utilize it.{}\n", open.repeat(n), close.repeat(n))
        };
        let unread = Some(Problem::Unread {
            why: nesting::reason(),
        });
        for (format, source) in [
            (Format::Org, deep("[fn::", "]")),
            (Format::Org, deep("a_{", "}")),
            (Format::Org, deep("*/", "/*")),
            (Format::Org, deep("*a /b ", "")),
            (Format::Asciidoc, deep("*a _b ", "")),
        ] {
            assert_eq!(scan(format, &source, Options::default()).problem, unread);
        }
        for source in [deep("> ", ""), deep("- ", ""), deep("<a>", "</a>")] {
            let scanned = scan(Format::Mdx, &source, Options::default());
            assert!(!scanned.blocks.is_empty());
            assert_eq!(
                scanned.problem,
                Some(Problem::ReadAs {
                    format: Format::Markdown,
                    why: nesting::reason(),
                })
            );
        }
    }
}
