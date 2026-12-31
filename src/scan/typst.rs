//! Typst through `typst-syntax`, the parser of the Typst compiler. Prose:
//! paragraphs, headings (`=` and `#heading`, and `#title` as the
//! document's title), list, enum and term items, table cells, figure
//! captions, quotes, and footnote text, as a paragraph of its own. Raw
//! blocks are code. Set, show and let rules, imports, and code are
//! skipped. Inline control directives go in `//` and `/* */` comments.
//!
//! Markup goes the way Typst renders it: `*strong*` and `_emphasis_` drop
//! their markers, and the content of a function call such as
//! `#emph[…]` or `#link("…")[…]` is prose. Inline raw text, math, links,
//! references, and calls with no content, such as `#image("…")`, become
//! placeholders. A call's `alt` is a paragraph of its own. Shorthands keep what the author typed, except `~`, a
//! space.

use std::mem;

use typst_syntax::{LinkedNode, SyntaxKind as K, ast, parse};

use super::block::{self, EndedLink};
use super::control::{self, Directive};
use super::decoded::{self, Escapes};
use super::view::ViewBuilder;
use super::{Block, Options, Scanned, Scope};

pub(super) fn scan(source: &str, options: Options<'_>) -> Scanned {
    let root = parse(source);
    let root = LinkedNode::new(&root);
    let mut s = Scanner {
        source,
        options,
        in_link: false,
        current: None,
        footnotes: Vec::new(),
        alts: Vec::new(),
        ended_links: Vec::new(),
        blocks: Vec::new(),
        directives: Vec::new(),
    };
    s.flow(&root, Scope::Paragraph, None);
    s.comments(&root);
    Scanned::new(s.blocks, s.directives)
}

/// What a function call is to the prose around it.
#[derive(Clone, Copy)]
enum Call {
    /// Its content is inline prose: `#emph[…]`.
    Inline,
    /// A block of this scope, and level if it's a heading.
    Block(Scope, Option<u8>),
    /// Each content argument is a block of this scope: a table's cells.
    Cells(Scope),
    /// Space: `#h(1em)`, `#linebreak()`.
    Space,
    /// A placeholder, and a paragraph of its own for its content.
    Footnote,
    /// A quote, inline unless `block: true`.
    Quote,
    /// A figure: its body, then its caption as a paragraph.
    Figure,
}

/// The call to `path`, such as `emph` or `table.cell`.
fn call(path: &str) -> Call {
    let name = match path.rsplit_once('.') {
        // Holds cells, like the table or grid it's in.
        Some((parent @ ("table" | "grid"), "header" | "footer")) => parent,
        Some((_, name)) => name,
        None => path,
    };
    match name {
        "heading" => Call::Block(Scope::Heading, Some(1)),
        "title" => Call::Block(Scope::Heading, Some(0)),
        "par" | "block" | "align" | "pad" | "columns" | "place" | "rect" | "square" | "circle"
        | "ellipse" | "stack" | "move" | "rotate" | "scale" => Call::Block(Scope::Paragraph, None),
        "list" | "enum" | "terms" => Call::Cells(Scope::List),
        "table" => Call::Cells(Scope::Table),
        "grid" => Call::Cells(Scope::Paragraph),
        "h" | "v" | "linebreak" | "parbreak" | "pagebreak" | "colbreak" => Call::Space,
        "footnote" => Call::Footnote,
        "quote" => Call::Quote,
        "figure" => Call::Figure,
        // Formatting, links, and functions a document defines.
        _ => Call::Inline,
    }
}

struct Scanner<'src, 'a> {
    source: &'src str,
    options: Options<'src>,
    /// Whether a link is around what's being read.
    in_link: bool,
    /// The block being read.
    current: Option<ViewBuilder>,
    /// The content of footnotes in it, each a paragraph after it.
    footnotes: Vec<LinkedNode<'a>>,
    /// The alt text of images in it, each a paragraph after it.
    alts: Vec<Block>,
    /// Links that ended since the last block did.
    ended_links: Vec<EndedLink>,
    blocks: Vec<Block>,
    directives: Vec<Directive>,
}

impl<'a> Scanner<'_, 'a> {
    /// Content that makes blocks of its own, markup or a call: each
    /// paragraph in it is a block of `kind`.
    fn flow(&mut self, content: &LinkedNode<'a>, kind: Scope, level: Option<u8>) {
        self.resume(kind, level);
        match content.kind() {
            K::FuncCall => self.func_call(content, kind, level),
            _ => self.items(content, kind, level),
        }
        self.close();
    }

    fn items(&mut self, node: &LinkedNode<'a>, kind: Scope, level: Option<u8>) {
        for child in node.children() {
            self.item(&child, kind, level);
        }
    }

    fn item(&mut self, node: &LinkedNode<'a>, kind: Scope, level: Option<u8>) {
        let at = node.offset();
        match node.kind() {
            K::Text | K::SmartQuote => self.push(node, kind, level),
            K::Space | K::Linebreak => self.space(at),
            K::Parbreak => {
                self.resume(kind, level);
            }
            K::Shorthand => match node.get().leaf_text().as_str() {
                "~" => self.space(at),
                // A soft hyphen joins the parts of a word.
                "-?" => {}
                _ => self.push(node, kind, level),
            },
            K::Escape => {
                let escaped = unescape(node.get().leaf_text());
                self.view(kind, level)
                    .push_rewritten(&escaped, node.range());
            }
            K::Strong | K::Emph | K::Markup | K::ContentBlock => self.items(node, kind, level),
            K::Raw if is_block_raw(node) => self.code(node),
            K::Raw | K::Link | K::Ref | K::Equation => self.view(kind, level).placeholder(at),
            K::Heading => {
                let marker = node.children().find(|c| c.kind() == K::HeadingMarker);
                let depth = marker.map_or(1, |m| m.range().len());
                if let Some(title) = child(node, K::Markup) {
                    self.flow(
                        &title,
                        Scope::Heading,
                        Some(u8::try_from(depth).unwrap_or(u8::MAX)),
                    );
                }
                self.resume(kind, level);
            }
            K::ListItem | K::EnumItem | K::TermItem => {
                for part in node.children().filter(|c| c.kind() == K::Markup) {
                    self.flow(&part, Scope::List, None);
                }
                self.resume(kind, level);
            }
            K::FuncCall => self.func_call(node, kind, level),
            // Code whose content shows: `#if x [shown] else [other]`.
            K::Conditional | K::ForLoop | K::WhileLoop | K::CodeBlock | K::Code => {
                self.items(node, kind, level);
            }
            // Comments, labels, set, show and let rules, imports, and code
            // with nothing to show.
            _ => {}
        }
    }

    fn func_call(&mut self, node: &LinkedNode<'a>, kind: Scope, level: Option<u8>) {
        let path = node
            .children()
            .find(|c| matches!(c.kind(), K::Ident | K::FieldAccess))
            .and_then(|c| self.source.get(c.range()))
            .unwrap_or_default();
        let Some(args) = child(node, K::Args) else {
            return;
        };
        let content: Vec<LinkedNode<'a>> = args.children().filter(is_content).collect();
        let named = |key: &str| {
            args.children()
                .filter(|c| c.kind() == K::Named)
                .find_map(|n| {
                    let mut parts = n.children();
                    let ident = parts.next()?;
                    (ident.get().leaf_text() == key)
                        .then(|| parts.next_back())
                        .flatten()
                })
        };
        if let Some(alt) = named("alt").filter(|a| a.kind() == K::Str) {
            self.alt(&alt);
        }
        let is_link = path == "link";
        match call(path) {
            Call::Inline if content.is_empty() => {
                self.view(kind, level).placeholder(node.offset());
            }
            Call::Inline => {
                let first = self.blocks.len();
                let around = self.in_link;
                if is_link {
                    self.view(kind, level).open_link();
                    self.in_link = true;
                }
                for (i, c) in content.iter().enumerate() {
                    if i > 0 {
                        self.space(c.offset());
                    }
                    self.item(c, kind, level);
                }
                if is_link {
                    self.in_link = around;
                    if let Some(view) = self.current.as_mut() {
                        view.close_link();
                    }
                    self.ended_links.push(EndedLink {
                        first_block: first,
                        span: node.range(),
                    });
                }
            }
            Call::Block(block, heading) => {
                let heading = match named("level") {
                    Some(n) if heading.is_some() => n.get().leaf_text().parse().ok().or(heading),
                    _ => heading,
                };
                for c in &content {
                    self.flow(c, block, heading);
                }
                self.resume(kind, level);
            }
            Call::Cells(cells) => {
                for c in &content {
                    self.flow(c, cells, None);
                }
                self.resume(kind, level);
            }
            Call::Space => self.space(node.offset()),
            Call::Footnote => {
                self.view(kind, level).placeholder(node.offset());
                self.footnotes.extend(content);
            }
            Call::Quote if named("block").is_some_and(|b| b.get().leaf_text() == "true") => {
                for c in &content {
                    self.flow(c, Scope::Blockquote, None);
                }
                self.resume(kind, level);
            }
            Call::Quote => {
                let range = node.range();
                self.view(kind, level)
                    .push_rewritten("\u{201C}", range.start..range.start + 1);
                for c in &content {
                    self.item(c, kind, level);
                }
                self.view(kind, level)
                    .push_rewritten("\u{201D}", range.end - 1..range.end);
            }
            Call::Figure => {
                for c in &content {
                    self.flow(c, Scope::Paragraph, None);
                }
                if let Some(caption) = named("caption").filter(is_content) {
                    self.flow(&caption, Scope::Paragraph, None);
                }
                self.resume(kind, level);
            }
        }
    }

    /// The string `alt`, as a paragraph of its own.
    fn alt(&mut self, alt: &LinkedNode<'a>) {
        let written = alt.get().leaf_text();
        let value = alt.cast::<ast::Str>().map(ast::Str::get);
        let raw = written.strip_prefix('"').and_then(|t| t.strip_suffix('"'));
        if let (Some(value), Some(raw)) = (value, raw) {
            let mut view = ViewBuilder::new(Scope::Paragraph, None);
            decoded::push(&mut view, &value, raw, alt.offset() + 1, Escapes::Typst);
            self.alts.extend(view.finish());
        }
    }

    /// Raw text that's a block: code, checked only on request.
    fn code(&mut self, raw: &LinkedNode<'a>) {
        self.close();
        if self.options.code_blocks {
            let mut view = ViewBuilder::new(Scope::Code, None);
            for text in raw.children().filter(|c| c.kind() == K::Text) {
                if let Some(t) = self.source.get(text.range()) {
                    view.push_source(t, text.offset());
                }
            }
            self.blocks.extend(view.finish());
        }
    }

    /// Directives in comments, anywhere in the document.
    fn comments(&mut self, node: &LinkedNode<'a>) {
        for child in node.children() {
            let text = child.get().leaf_text();
            let body = match child.kind() {
                K::LineComment => text.strip_prefix("//"),
                K::BlockComment => text
                    .strip_prefix("/*")
                    .map(|t| t.strip_suffix("*/").unwrap_or(t)),
                _ => {
                    self.comments(&child);
                    continue;
                }
            };
            let start = child.offset() + 2;
            if let Some(d) = body.and_then(|b| control::parse(b, child.range().end, |k| start + k))
            {
                self.directives.push(d);
            }
        }
    }

    fn push(&mut self, node: &LinkedNode<'a>, kind: Scope, level: Option<u8>) {
        if let Some(text) = self.source.get(node.range()) {
            self.view(kind, level).push_source(text, node.offset());
        }
    }

    fn space(&mut self, at: usize) {
        if let Some(view) = self.current.as_mut() {
            view.space(at);
        }
    }

    /// The open block, opening one of `kind` if none is.
    fn view(&mut self, kind: Scope, level: Option<u8>) -> &mut ViewBuilder {
        let in_link = self.in_link;
        self.current
            .get_or_insert_with(|| new_view(kind, level, in_link))
    }

    /// After a block inside markup, the markup reads on in a new block.
    fn resume(&mut self, kind: Scope, level: Option<u8>) {
        self.close();
        self.current = Some(new_view(kind, level, self.in_link));
    }

    /// Ends the open block, and reads the footnotes in it.
    fn close(&mut self) {
        if let Some(block) = self.current.take().and_then(ViewBuilder::finish) {
            self.blocks.push(block);
        }
        block::drop_split_links(&mut self.blocks, mem::take(&mut self.ended_links));
        self.blocks.append(&mut self.alts);
        // A footnote isn't text of a link around it.
        let around = mem::replace(&mut self.in_link, false);
        for note in mem::take(&mut self.footnotes) {
            self.flow(&note, Scope::Paragraph, None);
        }
        self.in_link = around;
    }
}

/// A block of `kind`. One that starts inside a link starts with it.
fn new_view(kind: Scope, level: Option<u8>, in_link: bool) -> ViewBuilder {
    let mut view = ViewBuilder::new(kind, level);
    if in_link {
        view.open_link();
    }
    view
}

/// Whether an argument can hold prose: `[…]`, or a call.
fn is_content(argument: &LinkedNode<'_>) -> bool {
    matches!(argument.kind(), K::ContentBlock | K::FuncCall)
}

/// `node`'s first child of `kind`.
fn child<'a>(node: &LinkedNode<'a>, kind: K) -> Option<LinkedNode<'a>> {
    node.children().find(|c| c.kind() == kind)
}

/// Raw text in three or more backticks, over more than one line: a block.
fn is_block_raw(raw: &LinkedNode<'_>) -> bool {
    let fence = child(raw, K::RawDelim).is_some_and(|d| d.range().len() >= 3);
    fence && raw.get().full_text().contains('\n')
}

/// What an escape stands for: `\#` is `#`, `\u{1F600}` is 😀.
fn unescape(escape: &str) -> String {
    let rest = escape.strip_prefix('\\').unwrap_or(escape);
    let code = rest
        .strip_prefix("u{")
        .and_then(|h| h.strip_suffix('}'))
        .and_then(|h| u32::from_str_radix(h, 16).ok());
    match code {
        Some(c) => char::from_u32(c).map(String::from).unwrap_or_default(),
        None => rest.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{levels, texts};
    use super::*;

    fn prose(src: &str) -> Vec<String> {
        texts(&scan(src, Options::default()).blocks)
            .into_iter()
            .map(|t| t.replace('\u{1A}', "#"))
            .collect()
    }

    fn kinds(src: &str) -> Vec<(Scope, String)> {
        scan(src, Options::default())
            .blocks
            .into_iter()
            .map(|b| (b.kind, b.text.replace('\u{1A}', "#")))
            .collect()
    }

    #[test]
    fn alt_text_and_links() {
        let src = "See #image(\"a.png\", alt: \"the \\\"new\\\" logo\") #link(\"b\")[here].\n\n#figure(image(\"c.png\", alt: \"A chart\"), caption: [Sales])\n";
        let blocks = scan(src, Options::default()).blocks;
        assert_eq!(
            texts(&blocks),
            ["See \u{1A} here.", "the \"new\" logo", "A chart", "Sales"]
        );
        assert_eq!(super::super::tests::links(&blocks), ["here"]);
        assert_eq!(&src[blocks[2].source_range(src, 0..7)], "A chart");
    }

    #[test]
    fn escapes_in_alt_text_map_to_source() {
        for (escape, shown) in [
            ("\\u{2014}", "\u{2014}"),
            ("\\u{1F600}", "\u{1F600}"),
            ("\\\\", "\\"),
            ("\\\"", "\""),
            // Typst leaves what isn't an escape as it's written.
            ("\\u{zz}", "\\u{zz}"),
            ("\\_", "\\_"),
        ] {
            let src = format!("#image(\"a.png\", alt: \"Sales {escape} we utilize it\")\n");
            let blocks = scan(&src, Options::default()).blocks;
            assert_eq!(texts(&blocks), [format!("Sales {shown} we utilize it")]);
            let at = blocks[0].text.find("utilize").unwrap();
            let source = blocks[0].source_range(&src, at..at + "utilize".len());
            assert_eq!(&src[source], "utilize", "{escape}");
        }
    }

    #[test]
    fn headings_and_paragraphs() {
        let src = "#set page(width: 10cm)\n#let x = 1\n#title[The title]\n= One <intro>\nSome text\nwraps.\n\nNext.\n== Two\n#heading(level: 3)[Three]\n";
        let blocks = scan(src, Options::default()).blocks;
        assert_eq!(
            levels(&blocks),
            [
                ("The title", Some(0)),
                ("One", Some(1)),
                ("Some text wraps.", None),
                ("Next.", None),
                ("Two", Some(2)),
                ("Three", Some(3)),
            ]
        );
    }

    #[test]
    fn inline_markup() {
        let src = "Some *very* _unique_ text with `code`, $x^2$, @intro, https://typst.app, \
                   #emph[emphasized], #link(\"https://x.org\")[the docs], #image(\"a.png\"), \
                   #lorem(3), and~nbsp, ex-?ample, it's -- \\#1.\n";
        assert_eq!(
            prose(src),
            [
                "Some very unique text with #, #, #, #, emphasized, the docs, #, #, \
                 and nbsp, example, it's -- #1."
            ]
        );
    }

    #[test]
    fn lists_tables_figures_and_quotes() {
        let src = "- item one\n  - nested\n+ enum two\n/ Term: description\n\n#table(columns: 2, [Cell one], table.cell[Cell two])\n#figure(image(\"a.png\"), caption: [A caption.])\n#quote(block: true)[Quoted text.]\nShe said #quote[obviously] no.\n";
        assert_eq!(
            kinds(src),
            [
                (Scope::List, "item one".into()),
                (Scope::List, "nested".into()),
                (Scope::List, "enum two".into()),
                (Scope::List, "Term".into()),
                (Scope::List, "description".into()),
                (Scope::Table, "Cell one".into()),
                (Scope::Table, "Cell two".into()),
                (Scope::Paragraph, "A caption.".into()),
                (Scope::Blockquote, "Quoted text.".into()),
                (Scope::Paragraph, "She said “obviously” no.".into()),
            ]
        );
    }

    #[test]
    fn calls_in_arguments_are_prose() {
        let one = |src: &str, scope: Scope, text: &str| {
            assert_eq!(kinds(src), [(scope, text.to_owned())], "{src}");
        };
        one(
            "#align(center, text(size: 2em)[Some text.])",
            Scope::Paragraph,
            "Some text.",
        );
        one(
            "#align(center, block(emph[Some text.]))",
            Scope::Paragraph,
            "Some text.",
        );
        one(
            "#quote(block: true, emph[Some text.])",
            Scope::Blockquote,
            "Some text.",
        );
        one(
            "#figure(image(\"a.png\"), caption: text(red)[A caption.])",
            Scope::Paragraph,
            "A caption.",
        );
        assert_eq!(
            prose("Main#footnote(text(red)[The note.]) text."),
            ["Main# text.", "The note."]
        );
    }

    #[test]
    fn calls_that_make_blocks_dont_join_their_neighbors() {
        assert_eq!(
            prose("Before #table(table.cell[One], table.cell[Two]) after."),
            ["Before", "One", "Two", "after."]
        );
    }

    #[test]
    fn table_headers_and_footers_are_cells() {
        let cell = |s: &str| (Scope::Table, s.to_owned());
        assert_eq!(
            kinds(
                "#table(columns: 2, table.header[Name][Age], [Bob], [Four], table.footer([End], table.cell[Last]))"
            ),
            ["Name", "Age", "Bob", "Four", "End", "Last"].map(cell)
        );
        assert_eq!(
            kinds("#grid(grid.header[One][Two])"),
            [
                (Scope::Paragraph, "One".into()),
                (Scope::Paragraph, "Two".into())
            ]
        );
    }

    #[test]
    fn content_arguments_dont_run_together() {
        assert_eq!(prose("See #note[one][two] here."), ["See one two here."]);
    }

    #[test]
    fn footnotes_are_paragraphs_of_their_own() {
        let src = "Main text#footnote[The *very* unique note.] more.\n";
        assert_eq!(prose(src), ["Main text# more.", "The very unique note."]);
        let blocks = scan(src, Options::default()).blocks;
        let note = &blocks[1];
        let i = note.text.find("very unique").unwrap();
        assert_eq!(&src[note.source_range(src, i..i + 11)], "very* unique");
    }

    #[test]
    fn code_blocks_on_request() {
        let src = "Prose.\n\n```rust\nlet utilize = 1;\n```\n";
        assert_eq!(prose(src), ["Prose."]);
        let options = Options {
            code_blocks: true,
            ..Options::default()
        };
        let blocks = scan(src, options).blocks;
        assert_eq!(texts(&blocks), ["Prose.", "let utilize = 1;"]);
        assert_eq!(blocks[1].kind, Scope::Code);
    }

    #[test]
    fn spans_map_to_source() {
        let src = "= A *very*\nSome _very_\nunique text.\n";
        let blocks = scan(src, Options::default()).blocks;
        let b = &blocks[1];
        let i = b.text.find("very unique").unwrap();
        assert_eq!(&src[b.source_range(src, i..i + 11)], "very_\nunique");
    }

    #[test]
    fn directives_in_comments() {
        let src = "// proserunner-disable a/b -- why\nText. /* proserunner-enable */ more.\n#figure(\n  // proserunner-disable-next-line\n  [x])\n";
        let scanned = scan(src, Options::default());
        let found: Vec<_> = scanned
            .directives
            .iter()
            .map(|d| d.action.text.as_str())
            .collect();
        assert_eq!(found, ["disable", "enable", "disable-next-line"]);
        assert_eq!(&src[scanned.directives[0].ids[0].at..][..3], "a/b");
        assert_eq!(texts(&scanned.blocks)[0], "Text. more.");
    }

    #[test]
    fn a_link_in_many_paragraphs_is_whole_in_none() {
        let src = "See #link(\"a\")[Read more\n\nThe setup guide] or #link(\"b\")[here].\n\n#link(\"c\")[Learn more\n\n]\n";
        let blocks = scan(src, Options::default()).blocks;
        assert_eq!(
            texts(&blocks),
            ["See Read more", "The setup guide or here.", "Learn more"]
        );
        assert_eq!(super::super::tests::links(&blocks), ["here", "Learn more"]);
    }
    #[test]
    fn a_link_around_a_block_is_the_blocks() {
        for (src, links) in [
            ("#link(\"a\")[#block[here]]", vec!["here"]),
            ("#link(\"a\")[\n\nClick here]", vec!["Click here"]),
            ("#link(\"a\")[= Setup\n]", vec!["Setup"]),
            ("#link(\"a\")[#block[One] #block[Two]]", vec![]),
            // What's after the link isn't in it, nor is a footnote before it.
            ("#link(\"a\")[#block[here]] After.\n\nNext.", vec!["here"]),
            (
                "Text#footnote[A note.] #link(\"a\")[#block[here]]",
                vec!["here"],
            ),
        ] {
            let blocks = scan(src, Options::default()).blocks;
            assert_eq!(super::super::tests::links(&blocks), links, "{src}");
        }
    }
}
