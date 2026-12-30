//! MDX through `markdown` (markdown-rs), which reads it as `@mdx-js/mdx`
//! does: CommonMark with GFM tables, footnotes, strikethrough and task
//! lists, and front matter, plus ESM, JSX and expressions. Prose is what
//! it is in Markdown, and the content of JSX elements is prose too, unless
//! the element is HTML that holds none, such as `<code>` or `<script>`,
//! and so are the strings `front_matter` reads. ESM (`import`, `export`)
//! and expressions (`{…}`) aren't prose; an expression in a sentence is a
//! placeholder. So is an image, whose alt text, in Markdown or JSX, is a
//! paragraph of its own after the block it's in. Inline control directives go in comment expressions:
//! `{/* proserunner-disable */}`.
//!
//! A file that isn't valid MDX, or that nests too deep to read as MDX, is
//! read as Markdown.

use std::mem;

use markdown::mdast::{
    AttributeContent, AttributeValue, Image, ImageReference, Node, ReferenceKind,
};
use markdown::message::Message;
use markdown::{Constructs, MdxSignal, ParseOptions, to_mdast};

use super::block;
use super::control::{self, Directive};
use super::decoded::{self, Escapes};
use super::front_matter::{self, Syntax};
use super::view::ViewBuilder;
use super::{
    Block, Format, Options, Problem, Scanned, Scope, html, markdown as commonmark, nesting,
};
use crate::contain;

pub(super) fn scan(source: &str, options: Options<'_>) -> Scanned {
    let root = match read(source) {
        Ok(root) => root,
        Err(why) => {
            let mut scanned = commonmark::scan(source, options);
            scanned.problem = Some(Problem::ReadAs {
                format: Format::Markdown,
                why,
            });
            return scanned;
        }
    };
    let mut s = Scanner {
        source,
        options,
        in_link: false,
        alts: Vec::new(),
        blocks: Vec::new(),
        directives: Vec::new(),
    };
    s.children(&root, Scope::Paragraph);
    Scanned::new(s.blocks, s.directives)
}

/// `source` parsed, or why it can't be.
fn read(source: &str) -> Result<Node, String> {
    if nesting::too_deep(source) {
        return Err(nesting::reason());
    }
    // markdown-rs panics on some input, such as `<A>x⏎---⏎`.
    contain::catch(|| parse(source))?.map_err(|e| format!("it isn't valid MDX ({e})"))
}

fn parse(source: &str) -> Result<Node, Message> {
    let options = ParseOptions {
        constructs: Constructs {
            frontmatter: true,
            gfm_footnote_definition: true,
            gfm_label_start_footnote: true,
            gfm_strikethrough: true,
            gfm_table: true,
            gfm_task_list_item: true,
            ..Constructs::mdx()
        },
        // Without a parser for ESM, `import` and `export` lines would be
        // paragraphs.
        mdx_esm_parse: Some(Box::new(esm)),
        ..ParseOptions::default()
    };
    to_mdast(source, &options)
}

/// Whether `code`, ESM read so far, is whole. ESM is never prose, so it
/// isn't parsed: as markdown-rs does for an expression when it has no
/// parser for it, ESM ends where its brackets balance.
fn esm(code: &str) -> MdxSignal {
    let depth = code.bytes().fold(0_i64, |depth, b| match b {
        b'{' | b'(' | b'[' => depth + 1,
        b'}' | b')' | b']' => depth - 1,
        _ => depth,
    });
    if depth > 0 {
        MdxSignal::Eof(
            "Unexpected end of file in ESM".into(),
            Box::new("proserunner".into()),
            Box::new("esm".into()),
        )
    } else {
        MdxSignal::Ok
    }
}

struct Scanner<'src> {
    source: &'src str,
    options: Options<'src>,
    /// Whether a link is around the blocks being read.
    in_link: bool,
    /// The alt text of images in the block being read.
    alts: Vec<Block>,
    blocks: Vec<Block>,
    directives: Vec<Directive>,
}

impl Scanner<'_> {
    fn children(&mut self, node: &Node, scope: Scope) {
        for child in node.children().into_iter().flatten() {
            self.block(child, scope);
        }
    }

    fn block(&mut self, node: &Node, scope: Scope) {
        match node {
            Node::Paragraph(_) => self.prose(node, scope, None),
            Node::Heading(h) => self.prose(node, Scope::Heading, Some(h.depth)),
            Node::List(_) | Node::ListItem(_) => self.children(node, Scope::List),
            Node::Blockquote(_) => self.children(node, Scope::Blockquote),
            Node::TableCell(_) => self.prose(node, Scope::Table, None),
            Node::Code(code) if self.options.code_blocks => {
                let mut view = ViewBuilder::new(Scope::Code, None);
                if let Some((start, end)) = range(node) {
                    match self.fenced(start, end, &code.value) {
                        Some(at) => view.push_source(&code.value, at),
                        None => view.push_rewritten(&code.value, start..end),
                    }
                }
                self.blocks.extend(view.finish());
            }
            Node::Yaml(yaml) => self.front_matter(node, &yaml.value, Syntax::Yaml),
            Node::Toml(toml) => self.front_matter(node, &toml.value, Syntax::Toml),
            Node::MdxJsxFlowElement(element) => match element.name.as_deref() {
                Some(name) if is_image(name) => {
                    self.jsx_alt(node, &element.attributes);
                    self.blocks.append(&mut self.alts);
                    self.children(node, scope);
                }
                Some(name) if html::is_opaque(name) => {}
                Some(name) if is_link(name, &element.attributes) => {
                    let first = self.blocks.len();
                    let around = mem::replace(&mut self.in_link, true);
                    self.children(node, scope);
                    self.in_link = around;
                    if let Some((start, end)) = range(node) {
                        block::drop_split_link(&mut self.blocks[first..], &(start..end));
                    }
                }
                _ => self.children(node, scope),
            },
            Node::MdxFlowExpression(_) => self.directive(node),
            Node::Root(_) | Node::Table(_) | Node::TableRow(_) | Node::FootnoteDefinition(_) => {
                self.children(node, scope)
            }
            // ESM, code, math, definitions and breaks.
            _ => {}
        }
    }

    /// Front matter whose text is `value`.
    fn front_matter(&mut self, node: &Node, value: &str, syntax: Syntax) {
        let Some(at) = range(node).and_then(|(start, end)| self.fenced(start, end, value)) else {
            return;
        };
        let blocks = front_matter::blocks(syntax, value, at, self.options.front_matter);
        self.blocks.extend(blocks);
    }

    /// Where `value`, the text of the fenced node at `start..end`, starts
    /// in the source: after the opening fence's line, so a fence's own
    /// characters are never taken for it. MDX has no indented code.
    fn fenced(&self, start: usize, end: usize, value: &str) -> Option<usize> {
        let raw = self.source.get(start..end)?;
        let open = raw.find('\n')? + 1;
        raw[open..].find(value).map(|k| start + open + k)
    }

    /// A block of prose: `node`'s inline content. Inside a link, all of it
    /// is text of the link.
    fn prose(&mut self, node: &Node, kind: Scope, level: Option<u8>) {
        let mut view = ViewBuilder::new(kind, level);
        if self.in_link {
            view.open_link();
        }
        self.inlines(&mut view, node);
        self.blocks.extend(view.finish());
        self.blocks.append(&mut self.alts);
    }

    fn inlines(&mut self, view: &mut ViewBuilder, node: &Node) {
        for child in node.children().into_iter().flatten() {
            let Some((start, end)) = range(child) else {
                continue;
            };
            match child {
                Node::Text(text) => self.text(view, &text.value, start, end),
                Node::Emphasis(_) | Node::Strong(_) | Node::Delete(_) => self.inlines(view, child),
                Node::Link(_) | Node::LinkReference(_) => self.link(view, child),
                Node::Image(Image { alt, .. }) => {
                    view.placeholder(start);
                    self.alt(alt, None, start, end);
                }
                Node::ImageReference(ImageReference {
                    alt,
                    reference_kind,
                    ..
                }) => {
                    view.placeholder(start);
                    self.alt(alt, Some(*reference_kind), start, end);
                }
                Node::Break(_) => view.space(start),
                Node::MdxJsxTextElement(element) => match element.name.as_deref() {
                    Some("br") => view.space(start),
                    Some(name) if is_image(name) => {
                        if element.children.is_empty() {
                            view.placeholder(start);
                        }
                        self.jsx_alt(child, &element.attributes);
                        self.inlines(view, child);
                    }
                    Some(name)
                        if is_link(name, &element.attributes) && !element.children.is_empty() =>
                    {
                        self.link(view, child);
                    }
                    Some(name)
                        if html::is_opaque(name)
                            || (element.children.is_empty() && is_component(name)) =>
                    {
                        view.placeholder(start);
                    }
                    _ => self.inlines(view, child),
                },
                Node::MdxTextExpression(_) => {
                    self.directive(child);
                    view.placeholder(start);
                }
                // Code, math, footnote references.
                _ => view.placeholder(start),
            }
        }
    }

    fn link(&mut self, view: &mut ViewBuilder, node: &Node) {
        view.open_link();
        self.inlines(view, node);
        view.close_link();
    }

    /// The alt text of a Markdown image at `start..end`, with the kind of
    /// reference it is, if it's one. The parser's `value` for it has lost
    /// its markup, so the Markdown scanner reads the image again. When it
    /// can't, as when a block quote's `>` is between the lines of one,
    /// `value` is the text.
    fn alt(&mut self, value: &str, reference: Option<ReferenceKind>, start: usize, end: usize) {
        let image = self.source.get(start..end).unwrap_or("");
        // `![alt][]` is `![alt]`.
        let image = image.strip_suffix("[]").unwrap_or(image);
        let definition = reference
            .and_then(|kind| label(image, kind))
            .map_or(String::new(), |label| format!("\n\n{label}: #"));
        let defined = format!("{image}{definition}");
        if let Some(blocks) = commonmark::alt(&defined, image.len(), self.options) {
            let mut scanned = Scanned::new(blocks, Vec::new());
            scanned.shift(start);
            self.alts.extend(scanned.blocks);
            return;
        }
        let at = start + "![".len();
        let mut view = ViewBuilder::new(Scope::Paragraph, None);
        self.text(&mut view, value, at, end.max(at));
        self.alts.extend(view.finish());
    }

    /// The `alt` in `attributes`, those of the JSX element `node`, when
    /// it's a string and not an expression.
    fn jsx_alt(&mut self, node: &Node, attributes: &[AttributeContent]) {
        let has_alt = attributes.iter().any(|a| {
            matches!(a, AttributeContent::Property(p)
                if p.name == "alt" && matches!(p.value, Some(AttributeValue::Literal(_))))
        });
        let Some((start, end)) = range(node).filter(|_| has_alt) else {
            return;
        };
        let Some(raw) = self.source.get(start..end) else {
            return;
        };
        if let Some((at, text)) = quoted_alt(raw) {
            self.alts.extend(html::alt(text, start + at));
        }
    }

    /// `value`, text that markdown-rs read from source `start..end`, with
    /// escapes and references decoded and indentation left out.
    fn text(&self, view: &mut ViewBuilder, value: &str, start: usize, end: usize) {
        match self.source.get(start..end) {
            Some(raw) => decoded::push(view, value, raw, start, Escapes::Markdown),
            None => view.push_rewritten(value, start..end),
        }
    }

    /// A directive in a comment expression: `{/* proserunner-… */}`.
    fn directive(&mut self, node: &Node) {
        let Some((start, end)) = range(node) else {
            return;
        };
        let Some(raw) = self.source.get(start..end) else {
            return;
        };
        let inner = raw.trim_start_matches('{').trim_end_matches('}').trim();
        let Some(body) = inner.strip_prefix("/*").and_then(|b| b.strip_suffix("*/")) else {
            return;
        };
        let at = start + raw.find("/*").map_or(0, |k| k + 2);
        if let Some(d) = control::parse(body, end, |k| at + k) {
            self.directives.push(d);
        }
    }
}

/// The label that `image`, a reference of `kind`, ends with, in its
/// brackets. The parser's own has lost its markup or some of its spaces.
fn label(image: &str, kind: ReferenceKind) -> Option<&str> {
    let start = match kind {
        ReferenceKind::Full => image.rfind('[')?,
        ReferenceKind::Collapsed | ReferenceKind::Shortcut => "!".len(),
    };
    image.get(start..)
}

/// Whether a JSX name is an image: HTML's, or the component that Next.js
/// and Astro have for one.
fn is_image(name: &str) -> bool {
    matches!(name, "img" | "Image")
}

/// Whether a JSX element is a link: HTML's, or the component that Next.js
/// and others have for one, which can name its target something else. A
/// spread, `{...props}`, may hold an `href`.
fn is_link(name: &str, attributes: &[AttributeContent]) -> bool {
    let has_href = attributes.iter().any(|a| match a {
        AttributeContent::Property(p) => p.name == "href",
        AttributeContent::Expression(_) => true,
    });
    name == "Link" || html::is_link(name, has_href)
}

/// The string `alt` has in the source of a JSX tag, and where it starts.
/// The parser gives an attribute no position. What other attributes hold is
/// skipped, because it can have an `alt` of its own.
fn quoted_alt(tag: &str) -> Option<(usize, &str)> {
    let mut at = 0;
    loop {
        let value = at + tag[at..].find(['"', '\'', '{'])?;
        let rest = &tag[value..];
        if rest.starts_with('{') {
            // The parser ends an expression where its braces balance too.
            at = value + decoded::enclosed(rest, b'{', b'}')?;
            continue;
        }
        let len = rest[1..].find(&rest[..1])?;
        let name = tag[at..value].trim_end().strip_suffix('=');
        if name.and_then(|n| n.split_whitespace().next_back()) == Some("alt") {
            return Some((value + 1, &rest[1..=len]));
        }
        at = value + len + 2;
    }
}

/// Whether a JSX name is a component, which may show something with no
/// children, and not an HTML element: `Icon`, `ui.Icon`.
fn is_component(name: &str) -> bool {
    name.contains('.') || !name.starts_with(|c: char| c.is_ascii_lowercase())
}

/// `node`'s source range.
fn range(node: &Node) -> Option<(usize, usize)> {
    node.position().map(|p| (p.start.offset, p.end.offset))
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

    #[test]
    fn a_link_with_no_children_is_a_placeholder() {
        assert_eq!(
            prose(
                "Due to <Link href=\"/x\" /> the <a id=\"y\" />fact, see <Link href=\"/z\">this</Link>.\n"
            ),
            ["Due to # the fact, see this."]
        );
    }

    #[test]
    fn esm_jsx_and_expressions() {
        let src = "import {Chart} from './chart.js'\nexport const meta = {\n  title: 'x',\n  tags: [\n    {name: 'utilize'}\n  ]\n}\n\n# A *very* title\n\nText with {props.year} and <Kbd>Ctrl</Kbd>, <code>utilize()</code>.\n\n<Note type=\"info\">\n  Inside a **note**.\n</Note>\n\n<Chart year={2024} />\n\n<script>{`utilize`}</script>\n";
        let blocks = scan(src, Options::default()).blocks;
        assert_eq!(
            levels(&blocks),
            [
                ("A very title", Some(1)),
                ("Text with \u{1A} and Ctrl, \u{1A}.", None),
                ("Inside a note.", None),
            ]
        );
    }

    #[test]
    fn alt_text_is_a_paragraph_of_its_own() {
        let src = "See the ![the \\*new logo](a.png) and <img alt=\"a &amp; b\" src=\"x\" />.\n\n<Image\n  src={y}\n  alt='Wide one'\n/>\n\n<Image alt={z} />\n";
        assert_eq!(
            prose(src),
            ["See the # and #.", "the *new logo", "a & b", "Wide one"]
        );
        let blocks = scan(src, Options::default()).blocks;
        assert_eq!(&src[blocks[3].source_range(src, 0..8)], "Wide one");
    }

    #[test]
    fn what_an_image_component_holds_is_prose() {
        let src = "<Image alt=\"A logo\" src=\"a.png\">\n\nWe utilize it.\n\n</Image>\n\nSee <Image alt=\"b\">the caption</Image>.\n";
        assert_eq!(
            prose(src),
            ["A logo", "We utilize it.", "See the caption.", "b"]
        );
    }

    #[test]
    fn links_are_kept() {
        let src = "Read [here](a), [this page][r] or <a href=\"b\">that</a>.\n\n[r]: c\n";
        let blocks = scan(src, Options::default()).blocks;
        assert_eq!(
            super::super::tests::links(&blocks),
            ["here", "this page", "that"]
        );
    }

    #[test]
    fn an_anchor_with_no_href_is_not_a_link() {
        for (src, links) in [
            ("See <a id=\"more\">more</a> below.\n", vec![]),
            ("<a id=\"more\">\n  More\n</a>\n", vec![]),
            ("See <a href={url}>more</a> below.\n", vec!["more"]),
            ("See <a {...props}>more</a> below.\n", vec!["more"]),
            ("<a {...props}>\n  More\n</a>\n", vec!["More"]),
            ("See <Link to=\"/x\">more</Link> below.\n", vec!["more"]),
        ] {
            let blocks = scan(src, Options::default()).blocks;
            assert_eq!(super::super::tests::links(&blocks), links, "{src}");
        }
    }

    #[test]
    fn a_link_in_many_blocks_is_whole_in_none() {
        let src = "<Link href=\"/a\">\n  Click here\n</Link>\n\n<a href=\"/b\">\n  <div>\n    ## One\n\n    Two\n  </div>\n</a>\n\nAfter.\n";
        let blocks = scan(src, Options::default()).blocks;
        assert_eq!(texts(&blocks), ["Click here", "One", "Two", "After."]);
        assert_eq!(super::super::tests::links(&blocks), ["Click here"]);
    }

    #[test]
    fn alt_text_is_the_images_own() {
        for before in [
            "fallback={<img alt=\"Loading\" />}",
            "title='an alt=\"Loading\"'",
            "{...{a: {b: ' alt=\"Loading\"'}}}",
            "data-alt=\"Loading\"",
        ] {
            let src = format!("<Image {before} alt=\"We utilize it\" src=\"a.png\" />\n");
            assert_eq!(prose(&src), ["We utilize it"], "{before}");
        }
    }

    #[test]
    fn inline_elements_with_no_children() {
        assert_eq!(
            prose("one<br/>two and <Icon/> three\n"),
            ["one two and # three"]
        );
        assert_eq!(prose("A <ui.Icon /> b.\n"), ["A # b."]);
        // An anchor and a break opportunity show nothing.
        assert_eq!(
            prose("<a id=\"x\"/>Some long<wbr/>word.\n"),
            ["Some longword."]
        );
    }

    #[test]
    fn markdown_constructs() {
        let src = "---\nlayout: utilize\n---\n\n- [ ] item\n\n> quoted\n\n| a | b |\n| - | - |\n| c | d |\n\nText.[^1] ~~gone~~\n\n[^1]: A note.\n\n```js\nutilize()\n```\n";
        assert_eq!(
            prose(src),
            [
                "item",
                "quoted",
                "a",
                "b",
                "c",
                "d",
                "Text.# gone",
                "A note."
            ]
        );
        let options = Options {
            code_blocks: true,
            ..Options::default()
        };
        let blocks = scan(src, options).blocks;
        let code = blocks.iter().find(|b| b.kind == Scope::Code).unwrap();
        assert_eq!(
            &src[code.source_range(src, 0..code.text.len())],
            "utilize()"
        );
    }

    #[test]
    fn front_matter_is_read() {
        let src = "---\r\ntitle: A very unique title\r\nlayout: utilize\r\n---\r\n\nText.\n";
        let blocks = scan(src, Options::default()).blocks;
        assert_eq!(
            levels(&blocks),
            [("A very unique title", Some(0)), ("Text.", None)]
        );
        let b = &blocks[0];
        let i = b.text.find("very unique").unwrap();
        assert_eq!(&src[b.source_range(src, i..i + 11)], "very unique");

        let src = "+++\ndescription = 'In order to start.'\n+++\n\nText.\n";
        assert_eq!(prose(src), ["In order to start.", "Text."]);
    }

    #[test]
    fn front_matter_in_invalid_mdx_is_read_as_markdown() {
        let src = "---\ntitle: A title\n---\n\nText with <Unclosed.\n";
        assert_eq!(prose(src), ["A title", "Text with <Unclosed."]);
    }

    #[test]
    fn code_maps_past_its_fence() {
        let options = Options {
            code_blocks: true,
            ..Options::default()
        };
        let src = "```js\njs\n```\n";
        let b = &scan(src, options).blocks[0];
        assert_eq!(b.source_range(src, 0..2), 6..8);
    }

    #[test]
    fn decoded_text_maps_to_source() {
        let src = "- caf&eacute; \\*not\n  very unique.\n";
        let b = &scan(src, Options::default()).blocks[0];
        assert_eq!(b.text, "café *not very unique.");
        let i = b.text.find("very unique").unwrap();
        assert_eq!(&src[b.source_range(src, i..i + 11)], "very unique");
        let i = b.text.find('é').unwrap();
        assert_eq!(&src[b.source_range(src, i..i + 2)], "&eacute;");
    }

    #[test]
    fn invalid_mdx_is_read_as_markdown() {
        let src = "Text with <Unclosed and utilize.\n";
        assert_eq!(prose(src), ["Text with <Unclosed and utilize."]);
    }

    #[test]
    fn mdx_markdown_rs_panics_on_is_read_as_markdown() {
        let src = "<Note>A title\n---\n";
        assert_eq!(
            levels(&scan(src, Options::default()).blocks),
            [("\u{1A}A title", Some(2))]
        );
    }

    #[test]
    fn directives_in_comment_expressions() {
        let src =
            "{/* proserunner-disable a/b -- why */}\n\nText {/* proserunner-enable */} here.\n";
        let scanned = scan(src, Options::default());
        let found: Vec<_> = scanned
            .directives
            .iter()
            .map(|d| d.action.text.as_str())
            .collect();
        assert_eq!(found, ["disable", "enable"]);
        assert_eq!(&src[scanned.directives[0].ids[0].at..][..3], "a/b");
    }

    #[test]
    fn markup_in_alt_text_reads_as_in_markdown() {
        for image in [
            "![The *new* `utilize` logo we utilize](a.png)",
            "![The *new* `utilize` logo we utilize][r]",
            "![The *new* `utilize` logo we utilize][]",
            "![The *new* `utilize` logo we utilize]",
        ] {
            let src = format!(
                "- See {image}.\n\n[r]: a.png\n[The *new* `utilize` logo we utilize]: b.png\n"
            );
            let blocks = scan(&src, Options::default()).blocks;
            assert_eq!(
                texts(&blocks)[1..],
                ["The new \u{1A} logo we utilize"],
                "{image}"
            );
            let at = blocks[1].text.find("utilize").unwrap();
            let found = blocks[1].source_range(&src, at..at + "utilize".len());
            assert_eq!(found.start, src.find("we utilize").unwrap() + 3, "{image}");
            assert_eq!(&src[found], "utilize");
        }
    }

    #[test]
    fn alt_text_makes_no_blocks() {
        let blocks = scan("![1. Open it](a.png)\n", Options::default()).blocks;
        assert_eq!(texts(&blocks), ["1. Open it"]);
        assert_eq!(blocks[0].kind, Scope::Paragraph);
    }

    #[test]
    fn alt_text_over_quoted_lines() {
        assert_eq!(prose("> ![the new\n> logo](a.png)\n"), ["the new logo"]);
    }
}
