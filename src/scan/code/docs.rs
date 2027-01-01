//! A comment's text as Markdown, with what its documentation dialect
//! holds besides: tags, fields, sections, HTML and code without a fence.

use std::sync::LazyLock;

use regex::{Captures, Match, Regex};

use super::Dialect;
use super::comment::{self, Code, Comment};
use crate::prose::ends_with_mark;
use crate::scan::control::{self, Directive};
use crate::scan::decoded::{enclosed, whitespace};
use crate::scan::offset_map::OffsetMap;
use crate::scan::piece::{Piece, Text};
use crate::scan::{PLACEHOLDER, html};

/// A documentation tag at the start of a line, such as `@returns`. One
/// indented by four spaces is in an example, such as a decorator. A scoped
/// package, such as `@babel/core`, matches without a name.
static TAG: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^ {0,3}@(?:[\w.-]+/|([A-Za-z]\w*))").ok());

/// A field at the start of a line of a docstring: `:param name:`.
static FIELD: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^ {0,3}:[a-z]+(?:\s[^:]+)?:(?:\s|$)").ok());

/// A directive at the start of a line of a docstring: `.. note::`.
static RST_DIRECTIVE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\.\. ([a-z]+)::(?:\s|$)").ok());

/// What an item of a docstring's section describes: `name (type): `.
static ITEM: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\*{0,2}[\w.]+(?:\s*\(.*\))?:(?:\s|$)").ok());

/// What the indented lines below a line of a docstring hold, when they're
/// prose that belongs to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Body {
    Prose,
    /// Items, such as `name: What it is`, each with a body of its own.
    Items,
}

/// The sections of Google's docstrings with prose in them, in any case.
/// `Example:` isn't one: what's indented there after a blank line is code.
const SECTIONS: &[(Body, &[&str])] = &[
    (
        Body::Prose,
        &[
            "attention",
            "caution",
            "danger",
            "error",
            "hint",
            "important",
            "note",
            "notes",
            "references",
            "see also",
            "tip",
            "todo",
            "warning",
            "warnings",
        ],
    ),
    (
        Body::Items,
        &[
            "args",
            "arguments",
            "attributes",
            "keyword args",
            "keyword arguments",
            "methods",
            "other parameters",
            "parameters",
            "params",
            "raises",
            "receives",
            "return",
            "returns",
            "warns",
            "yield",
            "yields",
        ],
    ),
];

/// The reStructuredText directives with prose in them. Others, such as
/// `.. code-block::`, hold code or data.
const PROSE_DIRECTIVES: &[&str] = &[
    "admonition",
    "attention",
    "caution",
    "danger",
    "deprecated",
    "error",
    "hint",
    "important",
    "note",
    "seealso",
    "sidebar",
    "tip",
    "todo",
    "topic",
    "versionadded",
    "versionchanged",
    "versionremoved",
    "warning",
];

/// The name and type that `line` starts with, if it's an item of a section.
fn item(line: &str) -> Option<Match<'_>> {
    ITEM.as_ref()?.find(line)
}

/// What the indented lines below `line` hold, if they're prose. `in_items`
/// says whether `line` is where a section has its items.
fn body(line: &str, in_items: bool) -> Option<Body> {
    if let Some(name) = line.trim_end().strip_suffix(':')
        && let Some(&(body, _)) = SECTIONS
            .iter()
            .find(|(_, names)| names.iter().any(|n| n.eq_ignore_ascii_case(name)))
    {
        return Some(body);
    }
    let directive = RST_DIRECTIVE
        .as_ref()
        .and_then(|re| re.captures(line))
        .filter(|found| PROSE_DIRECTIVES.contains(&&found[1]))
        .and_then(|found| found.get(0));
    let field = || FIELD.as_ref()?.find(line);
    let item = || item(line).filter(|_| in_items);
    let start = directive.or_else(field).or_else(item)?;
    // A description that ends with a colon introduces code.
    let description = line[start.end()..].trim_end();
    (!description.ends_with(':')).then_some(Body::Prose)
}

/// The lines of a docstring without the indentation that says which section,
/// directive or field they belong to, since it would make code of them in
/// Markdown. What's indented more than that keeps the rest. Each item of a
/// section is a paragraph of its own.
pub(super) fn without_body_indent(lines: Vec<Piece<'_>>) -> Vec<Piece<'_>> {
    let mut out = Vec::with_capacity(lines.len());
    // The bodies that the line is in, each with its indentation.
    let mut bodies: Vec<(usize, Body)> = Vec::new();
    for (i, &whole) in lines.iter().enumerate() {
        if whole.is_blank() {
            out.push(whole);
            continue;
        }
        while bodies
            .pop_if(|(indent, _)| whole.indent() < *indent)
            .is_some()
        {}
        let (outer, kind) = bodies.last().copied().unwrap_or((0, Body::Prose));
        let line = whole.skip(outer);
        let in_items = kind == Body::Items;
        if in_items && item(line.text).is_some() {
            out.push(line.until(0));
        }
        if line.indent() == 0
            && let Some(body) = body(line.text, in_items)
        {
            let indent = lines[i + 1..]
                .iter()
                .filter(|l| !l.is_blank())
                .map(|l| l.indent())
                .take_while(|&indent| indent > outer)
                .min();
            bodies.extend(indent.map(|indent| (indent, body)));
        }
        out.push(line);
    }
    out
}

/// What a documentation tag is about, before its description. Any tag can
/// have a type in braces first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subject {
    /// A name: `@param {string} name Name of …` doesn't repeat a word.
    Name,
    /// The type, or a name when there's none in braces: `@throws {Foo} If …`
    /// and `@throws Foo If …`.
    Type,
    /// A symbol or a URL, or else prose: `@see Foo#bar` and `@see The guide`.
    Reference,
    /// A value, which is the rest of the line: `@default "some text"`.
    Value,
}

/// The tags that are about something. What follows any other is prose.
const SUBJECTS: &[(Subject, &[&str])] = &[
    (
        Subject::Name,
        &[
            "alias",
            "arg",
            "argument",
            "borrows",
            "callback",
            "class",
            "const",
            "constant",
            "emits",
            "event",
            "external",
            "fires",
            "func",
            "function",
            "host",
            "interface",
            "lends",
            "listens",
            "member",
            "memberOf",
            "memberof",
            "method",
            "mixes",
            "mixin",
            "module",
            "name",
            "namespace",
            "param",
            "prop",
            "property",
            "requires",
            "template",
            "typeParam",
            "typedef",
            "var",
        ],
    ),
    (
        Subject::Type,
        &["augments", "exception", "extends", "implements", "throws"],
    ),
    (Subject::Reference, &["see"]),
    (Subject::Value, &["default", "defaultValue", "defaultvalue"]),
];

/// What the tag `name` is about, if anything.
fn subject(name: &str) -> Option<Subject> {
    SUBJECTS
        .iter()
        .find(|(_, tags)| tags.contains(&name))
        .map(|&(subject, _)| subject)
}

/// The tag that code follows.
const EXAMPLE_TAG: &str = "example";

/// The inline tags, such as `{@code …}`, that hold code or a reference.
/// Others, such as `{@return …}`, hold prose.
const OPAQUE_TAGS: &[&str] = &[
    "code",
    "docRoot",
    "index",
    "inheritDoc",
    "link",
    "linkcode",
    "linkplain",
    "literal",
    "snippet",
    "systemProperty",
    "tutorial",
    "value",
];

/// What isn't Markdown in Javadoc and JSDoc: an inline tag, or an HTML
/// tag. Backticks are here because what's between them is as written.
static MARKUP: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"`+|\{@(?<tag>[A-Za-z]+)|<(?<end>/)?(?<element>[A-Za-z][A-Za-z0-9]*)(?:\s[^<>]*)?/?>",
    )
    .ok()
});

/// Goes around code that has no fence in the source. Longer than one that
/// code is likely to hold.
const FENCE: &str = "~~~~~~~~\n";

/// Where the first `</name>` in `text` ends, in any case.
fn end_tag(text: &str, name: &str) -> Option<usize> {
    text.match_indices("</").find_map(|(i, open)| {
        let at = i + open.len();
        let found = text.get(at..at + name.len())?;
        let rest = &text[at + name.len()..];
        let close = whitespace(rest);
        (found.eq_ignore_ascii_case(name) && rest[close..].starts_with('>'))
            .then_some(at + name.len() + close + 1)
    })
}

/// How much of `text`, which follows the tag `name`, isn't prose: a type,
/// which can go on for lines, the name of what the tag is about, and a dash
/// before the description, which would make a list of it.
fn tag_arguments(name: &str, text: &str) -> usize {
    let end = tag_subject(name, text);
    let dash = end + comment::indent(&text[end..]);
    let is_dash = text[dash..]
        .strip_prefix('-')
        .is_some_and(|rest| rest.starts_with(char::is_whitespace));
    if is_dash { dash + 1 } else { end }
}

/// The length of the type and the name that `text`, which follows the tag
/// `name`, starts with.
fn tag_subject(name: &str, text: &str) -> usize {
    let start = comment::indent(text);
    let group = enclosed(&text[start..], b'{', b'}');
    let is_inline_tag = text[start..].starts_with("{@");
    let typed = group
        .filter(|_| !is_inline_tag)
        .map_or(0, |len| start + len);
    let start = typed + comment::indent(&text[typed..]);
    match subject(name) {
        None => return typed,
        Some(Subject::Type) if typed > 0 => return typed,
        Some(Subject::Reference) => return start + reference(&text[start..]),
        Some(Subject::Value) => return start + value(&text[start..]),
        Some(Subject::Type | Subject::Name) => {}
    }
    let len = group.filter(|_| is_inline_tag).unwrap_or_else(|| {
        // A name in brackets can have a default value, with spaces in it.
        let optional = enclosed(&text[start..], b'[', b']').unwrap_or(0);
        let rest = &text[start + optional..];
        optional + rest.find(char::is_whitespace).unwrap_or(rest.len())
    });
    start + len
}

/// The length of the value that `text` starts with: its line, and all of a
/// list that goes on for more.
fn value(text: &str) -> usize {
    let list = enclosed(text, b'[', b']').unwrap_or(0);
    let rest = &text[list..];
    list + rest.find('\n').unwrap_or(rest.len())
}

/// The length of the symbol or URL that `text` starts with: a word with
/// punctuation in it, such as `Foo#bar(int, String)`, or one alone on its
/// line. 0 when it starts with prose, or with markup, which reads as what
/// it is.
fn reference(text: &str) -> usize {
    if text.starts_with(['<', '"', '{', '[', '`']) {
        return 0;
    }
    let word = &text[..text.find(char::is_whitespace).unwrap_or(text.len())];
    let len = word
        .find('(')
        .and_then(|open| enclosed(&text[open..], b'(', b')').map(|len| open + len))
        .unwrap_or(word.len());
    let is_symbol = word
        .trim_end_matches(['.', ',', ':', ';'])
        .contains(['#', '.', ':', '(', '/', '_', '~']);
    let is_alone = text[len..].lines().next().unwrap_or("").trim().is_empty();
    if is_symbol || is_alone { len } else { 0 }
}

/// Markdown put together from a comment.
impl Text {
    /// Adds `line` and the line break after it.
    fn push_line(&mut self, line: Piece<'_>) {
        self.push(line);
        self.insert("\n", line.end());
    }

    /// Whether what's next starts a paragraph.
    fn after_blank_line(&self) -> bool {
        self.text.ends_with("\n\n")
    }
}

impl<'src> Comment<'src> {
    /// The documentation tag that `line` starts with, and the line after
    /// it. In any other comment, an `@` is prose.
    fn tag(&self, line: Piece<'src>) -> Option<(&'src str, Piece<'src>)> {
        if !self.dialect.is_some_and(Dialect::is_tagged) {
            return None;
        }
        let name = TAG.as_ref()?.captures(line.text)?.get(1)?;
        Some((name.as_str(), line.skip(name.end())))
    }

    /// What's after the docstring field that `line` starts with.
    fn field(&self, line: Piece<'src>) -> Option<Piece<'src>> {
        if self.dialect != Some(Dialect::Doctest) {
            return None;
        }
        let field = FIELD.as_ref()?.find(line.text)?;
        Some(line.skip(field.end()).unindented())
    }

    /// The code without a fence of its own that `line`, line `i`, starts,
    /// and what of the line is in it.
    fn opens(&self, line: Piece<'src>, i: usize) -> Option<(Code<'src>, Piece<'src>)> {
        if self.dialect == Some(Dialect::Doctest) && line.is_doctest() {
            return Some((Code::Doctest, line));
        }
        let (name, rest) = self.tag(line)?;
        self.is_code_after(name, i).then_some((Code::Example, rest))
    }

    /// Whether `line` is past the list item or the indentation that `code`
    /// is in.
    fn is_past(code: Code<'_>, line: Piece<'src>) -> bool {
        let is_inside = match code {
            Code::Fence(_, indent) => line.indent() >= indent || line.is_indented(),
            Code::Example | Code::Doctest => true,
        };
        !line.is_blank() && !is_inside
    }

    /// Whether `line` ends `code`.
    fn ends(&self, code: Code<'_>, line: Piece<'src>) -> bool {
        match code {
            Code::Fence(open, _) => line.closes(open),
            Code::Example => self.tag(line).is_some(),
            Code::Doctest => line.is_blank(),
        }
    }

    /// The directive that line `i` is, unless this is documentation, or the
    /// line goes on with a sentence that mentions one.
    fn directive(&self, i: usize) -> Option<Directive> {
        if self.dialect.is_some() {
            return None;
        }
        let line = self.lines[i];
        // One that a block comment ends with ends after the closing marker.
        let is_last = self.lines[i + 1..].iter().all(|l| l.is_blank());
        let past = if self.marker.is_none() && is_last {
            self.span.end
        } else {
            line.end()
        };
        control::parse(line.text, past, |i| line.at + i)
            .filter(|d| d.has_only_ids() || !self.is_mid_sentence(i))
    }

    /// Whether the line before line `i` is prose that doesn't end a
    /// sentence, or introduce what's next with a colon.
    fn is_mid_sentence(&self, i: usize) -> bool {
        let Some(&before) = i.checked_sub(1).and_then(|i| self.lines.get(i)) else {
            return false;
        };
        let text = before.text.trim_end();
        !before.is_blank()
            && !before.is_banner()
            && !text.ends_with(':')
            && !ends_with_mark(text)
            && control::parse(text, before.end(), |i| before.at + i).is_none()
    }

    /// Its text as Markdown. Lines that are directives go to `directives`
    /// instead, and what a tag documents is a paragraph of its own. Code is
    /// as written, in a fence.
    pub(super) fn text(
        &self,
        source: &str,
        directives: &mut Vec<Directive>,
    ) -> (String, OffsetMap) {
        let mut out = Text::default();
        let mut code: Option<Code<'_>> = None;
        // What's before this source offset isn't prose, and is dealt with.
        let mut done = 0;
        let mut above = Above::Prose;
        for (i, &whole) in self.lines.iter().enumerate() {
            let mut line = whole;
            let end = line.end();
            if done > line.at {
                if done < end {
                    done = self.prose(source, line.from(done).unindented(), &mut out);
                    out.insert("\n", end);
                }
                continue;
            }
            code = code.filter(|&code| !Self::is_past(code, line));
            if let Some(open) = code {
                let ended = self.ends(open, line);
                if ended {
                    code = None;
                }
                // The source's own closing fence is part of the code.
                if !ended || matches!(open, Code::Fence(..)) {
                    out.push_line(line);
                    continue;
                }
                out.insert(FENCE, line.at);
            }
            if let Some((opened, first)) = self.opens(line, i) {
                out.insert("\n", line.at);
                out.insert(FENCE, line.at);
                out.push_line(first);
                code = Some(opened);
                continue;
            }

            let indented = line.is_indented() && above != Above::Prose;
            // One in a code block is an example.
            if !indented && let Some(directive) = self.directive(i) {
                directives.push(directive);
                line = line.skip(line.text.len());
            }
            above = Above::of(line, indented);
            if line.is_banner() {
                line = line.skip(line.text.len());
            }
            if let Some((name, rest)) = self.tag(line) {
                out.insert("\n", line.at);
                let arguments = source
                    .get(rest.at..self.end())
                    .map_or(0, |text| tag_arguments(name, text));
                done = rest.at + arguments;
                line = rest.from(done).unindented();
            } else if let Some(rest) = self.field(line) {
                out.insert("\n", line.at);
                line = rest;
            }
            code = line.opens_fence();
            if code.is_some() || indented {
                out.push(line);
            } else {
                // Without its tags, HTML's indentation would make code.
                if self.dialect.is_some_and(Dialect::is_tagged) && out.after_blank_line() {
                    line = line.unindented();
                }
                done = done.max(self.prose(source, line, &mut out));
            }
            out.insert("\n", end);
        }
        (out.text, out.map)
    }

    /// Where its text ends in the source.
    fn end(&self) -> usize {
        self.lines.last().map_or(self.span.end, |l| l.end())
    }

    /// Whether what follows the tag `name` on line `i` is code. When there's
    /// a fence in it, the fence says what is.
    fn is_code_after(&self, name: &str, i: usize) -> bool {
        name == EXAMPLE_TAG
            && !self.lines[i + 1..]
                .iter()
                .take_while(|&&l| self.tag(l).is_none())
                .any(|l| l.fence().is_some())
    }

    /// Adds `line` to `out`, with what isn't Markdown in it made so: HTML
    /// that starts or ends a block is a blank line, and code and references
    /// are placeholders. Returns where in the source the last of those ends,
    /// which can be lines on.
    fn prose(&self, source: &str, mut line: Piece<'_>, out: &mut Text) -> usize {
        let Some(dialect) = self.dialect.filter(|d| d.is_tagged()) else {
            out.push(line);
            return line.at;
        };
        while let Some(found) = MARKUP.as_ref().and_then(|re| re.captures(line.text)) {
            let Some(all) = found.get(0) else { break };
            let start = all.start();
            let at = line.at + start;
            let rest = source.get(at..self.end()).unwrap_or("");
            let (markup, len) = if is_component(&found, dialect, &source[..at]) {
                (Markup::Hidden, all.len())
            } else {
                markup(&found, &line.text[start..], rest)
            };
            if markup == Markup::Written {
                out.push(line.until(start + len));
                line = line.skip(start + len);
                continue;
            }
            out.push(line.until(start));
            match markup {
                Markup::Break => out.insert("\n\n", at),
                _ => out.insert(PLACEHOLDER.encode_utf8(&mut [0; 4]), at),
            }
            if at + len > line.end() {
                return at + len;
            }
            line = line.from(at + len);
            if markup == Markup::Break {
                line = line.unindented();
            }
        }
        out.push(line);
        line.at
    }
}

/// What's above a line, which says whether its indentation makes code of
/// it: in Markdown, an indented line is code after a blank line, or after
/// more code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Above {
    /// A line of prose, which an indented line goes on with.
    Prose,
    /// A blank line.
    Blank,
    /// A line of indented code.
    Code,
}

impl Above {
    /// What `line` is to the line below it. `indented` is whether it's
    /// indented code.
    fn of(line: Piece<'_>, indented: bool) -> Above {
        if indented {
            Above::Code
        } else if line.is_blank() {
            Above::Blank
        } else {
            Above::Prose
        }
    }
}

/// How something [`MARKUP`] finds reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Markup {
    /// As it's written.
    Written,
    /// As something hidden: code, a reference, or a component's tag.
    Hidden,
    /// As the end of a paragraph.
    Break,
}

/// Whether what `found` matched, after `before`, is a component's tag or a
/// type parameter, and not HTML: `<Dialog>`, or the `<P>` in `List<P>`.
/// HTML in Javadoc can be in uppercase, so there only what's before a name
/// tells.
fn is_component(found: &Captures<'_>, dialect: Dialect, before: &str) -> bool {
    let is_capitalized = found
        .name("element")
        .is_some_and(|name| name.as_str().starts_with(|c: char| c.is_ascii_uppercase()));
    let is_parameter = found.name("end").is_none()
        && before.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$'));
    is_capitalized && (dialect == Dialect::Jsdoc || is_parameter)
}

/// How what `found` matched reads, and its length. `line` and `rest` both
/// start with the match: `line` ends with its line, and `rest` with the
/// comment.
fn markup(found: &Captures<'_>, line: &str, rest: &str) -> (Markup, usize) {
    let all = &found[0];
    let (markup, len) = if let Some(tag) = found.name("tag") {
        let len = enclosed(rest, b'{', b'}').filter(|_| OPAQUE_TAGS.contains(&tag.as_str()));
        (Markup::Hidden, len)
    } else if let Some(element) = found.name("element") {
        let name = element.as_str().to_ascii_lowercase();
        let starts = found.name("end").is_none();
        if starts && name == "pre" {
            (Markup::Break, end_tag(rest, &name))
        } else if starts && html::is_code_text(&name) {
            (Markup::Hidden, end_tag(rest, &name))
        } else {
            let len = html::splits_prose(&name).then_some(all.len());
            (Markup::Break, len)
        }
    } else {
        (Markup::Written, code_span(line, all))
    };
    len.map_or((Markup::Written, all.len()), |len| (markup, len))
}

/// The length of the code span that `text` starts with, whose backticks are
/// `ticks`. `None` when nothing closes it.
fn code_span(text: &str, ticks: &str) -> Option<usize> {
    let after = &text[ticks.len()..];
    after
        .match_indices(ticks)
        .map(|(i, _)| (i, i + ticks.len()))
        .find(|&(i, end)| !after[..i].ends_with('`') && !after[end..].starts_with('`'))
        .map(|(_, end)| ticks.len() + end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_patterns_compile() {
        for pattern in [&TAG, &FIELD, &RST_DIRECTIVE, &ITEM, &MARKUP] {
            assert!(pattern.is_some());
        }
    }
}
