//! Comments in source code, through `tree-sitter`: the grammar says what's
//! a comment, so a `//` in a string isn't one. Docstrings are comments
//! too, in the languages that have them.
//!
//! A comment's text is Markdown, which most documentation tools read it as:
//! `` `code` `` is a placeholder and an indented example is code. Its
//! markers, such as `//` and the `*` down the side of a block, aren't part
//! of it, and line comments on lines next to each other are one comment.
//! Inline control directives are comments, or lines of one, but not of
//! documentation, where one is an example.
//!
//! Documentation has a [`Dialect`]: what it holds besides Markdown, such
//! as `{@code …}` in Javadoc. [`Comment::text`] turns that into Markdown.
//!
//! [`Grammar`] is all there is to a language.

use std::mem;
use std::ops::Range;
use std::sync::{LazyLock, OnceLock};

use regex::{Captures, Regex};
use tree_sitter::{Parser, Query, QueryCursor, StreamingIterator as _};

use super::control::{self, Directive};
use super::decoded::{enclosed, whitespace};
use super::offset_map::OffsetMap;
use super::{Options, PLACEHOLDER, Scanned, html, markdown};

/// A programming language whose comments are checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Language {
    /// Clojure and ClojureScript.
    Clojure,
    /// Go.
    Go,
    /// Java.
    Java,
    /// JavaScript, with JSX.
    Javascript,
    /// Python.
    Python,
    /// Rust.
    Rust,
    /// TypeScript with JSX.
    Tsx,
    /// TypeScript.
    Typescript,
}

/// What a language's documentation holds besides Markdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialect {
    /// Nothing.
    Markdown,
    /// What Javadoc and JSDoc have: HTML, inline tags such as `{@code …}`,
    /// and code after `@example`.
    Tagged,
    /// What Python's docstrings have: fields such as `:param name:`, and
    /// examples, which start with `>>>`.
    Doctest,
}

/// What reading a language's comments takes.
struct Grammar {
    name: &'static str,
    /// Lowercase, without the dot.
    extensions: &'static [&'static str],
    language: fn() -> tree_sitter::Language,
    /// What starts a line comment.
    line: &'static str,
    /// What starts a comment that's documentation.
    doc: &'static [&'static str],
    dialect: Dialect,
    /// Captures `@comment`, each comment with its markers, and `@doc`, each
    /// docstring with its quotes.
    query: &'static str,
}

/// What starts documentation in languages with `//` and `/* */` comments.
const C_DOC: &[&str] = &["///", "//!", "/**", "/*!"];

/// In languages whose grammars have one node for both kinds of comment.
const COMMENT: &str = "(comment) @comment";

/// In languages whose grammars tell the two apart.
const LINE_AND_BLOCK: &str = "[(line_comment) (block_comment)] @comment";

static CLOJURE: Grammar = Grammar {
    name: "clojure",
    extensions: &["clj", "cljs", "cljc", "bb"],
    language: || tree_sitter_clojure_orchard::LANGUAGE.into(),
    line: ";",
    doc: &[],
    dialect: Dialect::Markdown,
    // A string after the name a `def…` or `ns` form defines, or after the
    // schema of what it returns, unless it's the last thing in the form:
    // then it's the value. A `defmethod` has no docstring: its string is
    // what it dispatches on. `default-to` and the like define nothing.
    //
    // To this grammar a comment or a discarded `#_ form` is a form like any
    // other, so they're allowed between forms, and `@code` can't be one.
    query: r##"
        (comment) @comment
        (list_lit
          . [(comment) (dis_expr)]* . (sym_lit) @form
          . [(comment) (dis_expr)]* . (sym_lit)
          . [(comment) (dis_expr)]* . (str_lit) @doc
          . [(comment) (dis_expr)]* . (_) @code
          (#match? @form "^(.*/)?(def.*|ns)$")
          (#not-match? @form "^(.*/)?(defmethod|default.*)$")
          (#not-match? @code "^(;|#!|#_)"))
        (list_lit
          . [(comment) (dis_expr)]* . (sym_lit) @form
          . [(comment) (dis_expr)]* . (sym_lit)
          . [(comment) (dis_expr)]* . (kwd_lit)
          . [(comment) (dis_expr)]* . (_) @code
          . [(comment) (dis_expr)]* . (str_lit) @doc
          . [(comment) (dis_expr)]* . (_) @code
          (#match? @form "^(.*/)?def.*$")
          (#not-match? @form "^(.*/)?(defmethod|default.*)$")
          (#not-match? @code "^(;|#!|#_)"))
    "##,
};

static GO: Grammar = Grammar {
    name: "go",
    extensions: &["go"],
    language: || tree_sitter_go::LANGUAGE.into(),
    line: "//",
    doc: C_DOC,
    dialect: Dialect::Markdown,
    query: COMMENT,
};

static JAVA: Grammar = Grammar {
    name: "java",
    extensions: &["java"],
    language: || tree_sitter_java::LANGUAGE.into(),
    line: "//",
    doc: C_DOC,
    dialect: Dialect::Tagged,
    query: LINE_AND_BLOCK,
};

static JAVASCRIPT: Grammar = Grammar {
    name: "javascript",
    extensions: &["js", "jsx", "mjs", "cjs"],
    language: || tree_sitter_javascript::LANGUAGE.into(),
    line: "//",
    doc: C_DOC,
    dialect: Dialect::Tagged,
    query: COMMENT,
};

static PYTHON: Grammar = Grammar {
    name: "python",
    extensions: &["py", "pyi"],
    language: || tree_sitter_python::LANGUAGE.into(),
    line: "#",
    doc: &[],
    dialect: Dialect::Doctest,
    query: "
        (comment) @comment
        (module . (comment)* . (expression_statement . (string) @doc .))
        (class_definition body: (block . (expression_statement . (string) @doc .)))
        (function_definition body: (block . (expression_statement . (string) @doc .)))
    ",
};

static RUST: Grammar = Grammar {
    name: "rust",
    extensions: &["rs"],
    language: || tree_sitter_rust::LANGUAGE.into(),
    line: "//",
    doc: C_DOC,
    dialect: Dialect::Markdown,
    query: LINE_AND_BLOCK,
};

static TSX: Grammar = Grammar {
    name: "tsx",
    extensions: &["tsx"],
    language: || tree_sitter_typescript::LANGUAGE_TSX.into(),
    line: "//",
    doc: C_DOC,
    dialect: Dialect::Tagged,
    query: COMMENT,
};

static TYPESCRIPT: Grammar = Grammar {
    name: "typescript",
    extensions: &["ts", "mts", "cts"],
    language: || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
    line: "//",
    doc: C_DOC,
    dialect: Dialect::Tagged,
    query: COMMENT,
};

/// Every language, by name.
const LANGUAGES: [Language; 8] = [
    Language::Clojure,
    Language::Go,
    Language::Java,
    Language::Javascript,
    Language::Python,
    Language::Rust,
    Language::Tsx,
    Language::Typescript,
];

impl Language {
    /// Every language, by name.
    pub fn all() -> impl Iterator<Item = Language> {
        LANGUAGES.into_iter()
    }

    pub(super) fn name(self) -> &'static str {
        self.grammar().name
    }

    pub(super) fn extensions(self) -> &'static [&'static str] {
        self.grammar().extensions
    }

    fn grammar(self) -> &'static Grammar {
        match self {
            Language::Clojure => &CLOJURE,
            Language::Go => &GO,
            Language::Java => &JAVA,
            Language::Javascript => &JAVASCRIPT,
            Language::Python => &PYTHON,
            Language::Rust => &RUST,
            Language::Tsx => &TSX,
            Language::Typescript => &TYPESCRIPT,
        }
    }

    /// Its query, compiled once a run.
    fn query(self) -> Result<&'static Query, String> {
        static QUERIES: [OnceLock<Result<Query, String>>; LANGUAGES.len()] =
            [const { OnceLock::new() }; LANGUAGES.len()];
        let grammar = self.grammar();
        QUERIES[self as usize]
            .get_or_init(|| {
                Query::new(&(grammar.language)(), grammar.query).map_err(|e| e.to_string())
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}

/// Whether `c` is in what starts a line comment, `///` and `//!` included,
/// in any language.
pub(crate) fn is_line_marker(c: char) -> bool {
    c == '!' || Language::all().any(|l| l.grammar().line.contains(c))
}

pub(super) fn scan(language: Language, source: &str, options: Options<'_>) -> Scanned {
    let comments = match comments(language, source) {
        Ok(comments) => comments,
        Err(why) => return Scanned::unread(why),
    };
    let mut directives = Vec::new();
    let mut blocks = Vec::new();
    for comment in joined(source, comments) {
        let (text, map) = comment.text(source, &mut directives);
        let scanned = markdown::fragment(&text, options);
        blocks.extend(scanned.into_blocks_through(&map));
    }
    Scanned::new(blocks, directives)
}

/// The comments and docstrings of `source`, in order.
fn comments(language: Language, source: &str) -> Result<Vec<Comment<'_>>, String> {
    let grammar = language.grammar();
    let query = language.query()?;
    let mut parser = Parser::new();
    parser
        .set_language(&(grammar.language)())
        .map_err(|e| e.to_string())?;
    let tree = parser.parse(source, None).ok_or("its parser gave up")?;

    let mut found: Vec<(Range<usize>, bool)> = Vec::new();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());
    while let Some(m) = matches.next() {
        for capture in m.captures() {
            match query.capture_names().get(capture.index as usize) {
                Some(&"comment") => found.push((capture.node.byte_range(), false)),
                Some(&"doc") => found.push((capture.node.byte_range(), true)),
                _ => {}
            }
        }
    }
    found.sort_by_key(|(range, _)| (range.start, range.end));
    found.dedup();
    Ok(found
        .into_iter()
        .filter_map(|(range, is_doc)| {
            let text = source.get(range.clone())?.trim_end();
            if is_doc {
                docstring(text, range.start, grammar)
            } else {
                comment(text, range.start, grammar)
            }
        })
        .collect())
}

/// A line of a comment's text, without its markers, and where it starts.
#[derive(Debug, Clone, Copy)]
struct Line<'src> {
    at: usize,
    text: &'src str,
}

impl<'src> Line<'src> {
    /// The line without its first `n` bytes.
    fn skip(self, n: usize) -> Line<'src> {
        Line {
            at: self.at + n,
            text: &self.text[n..],
        }
    }

    fn is_blank(self) -> bool {
        self.text.trim().is_empty()
    }

    /// Whether it's a rule, such as `=====`, that sets off a section. In
    /// Markdown it would make a heading of the text above it. `~~~` is a
    /// code fence, but a longer line of `~` is a rule.
    fn is_banner(self) -> bool {
        let text = self.text.trim();
        text.len() >= 3
            && text != "~~~"
            && text
                .chars()
                .next()
                .is_some_and(|first| "=-*~_#+".contains(first) && text.chars().all(|c| c == first))
    }

    /// The `` ``` `` or `~~~` that starts a code block here, if one does.
    fn fence(self) -> Option<&'src str> {
        let text = self.text.trim_start();
        let mark = text.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let info = text.trim_start_matches(mark);
        let fence = &text[..text.len() - info.len()];
        // Inline code can start a line with three backticks too.
        (fence.len() >= 3 && !(mark == '`' && info.contains(mark))).then_some(fence)
    }

    /// Whether it ends the code block that `fence` started.
    fn closes(self, fence: &str) -> bool {
        let text = self.text.trim();
        text.starts_with(fence) && text.chars().all(|c| fence.starts_with(c))
    }

    fn indent(self) -> usize {
        indent(self.text)
    }
}

/// The length of the spaces and tabs `text` starts with.
fn indent(text: &str) -> usize {
    text.len() - text.trim_start_matches([' ', '\t']).len()
}

/// A comment, or line comments that read as one.
struct Comment<'src> {
    /// Where it is in the source, markers and all.
    span: Range<usize>,
    /// The marker of a line comment, such as `///`. `None` for the others,
    /// which don't join.
    marker: Option<&'src str>,
    /// What its documentation is written in. `None` for a comment that isn't
    /// documentation, which is the only kind that holds directives: one in
    /// documentation is an example.
    dialect: Option<Dialect>,
    lines: Vec<Line<'src>>,
}

/// The comment `text` at `at`, in `grammar`'s language. `None` for a `#!`
/// line, which is for the system.
fn comment<'src>(text: &'src str, at: usize, grammar: &Grammar) -> Option<Comment<'src>> {
    let span = at..at + text.len();
    let is_doc = grammar.doc.iter().any(|doc| text.starts_with(doc));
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
fn docstring<'src>(text: &'src str, at: usize, grammar: &Grammar) -> Option<Comment<'src>> {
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
    Some(Comment {
        span: at..at + text.len(),
        marker: None,
        dialect: Some(grammar.dialect),
        lines: without_indent(lines(body, at + start), 1),
    })
}

fn lines(text: &str, at: usize) -> Vec<Line<'_>> {
    let mut start = at;
    text.split('\n')
        .map(|line| {
            let at = start;
            start += line.len() + 1;
            Line {
                at,
                text: line.trim_end(),
            }
        })
        .collect()
}

/// `lines` without the `*` down their side, when every line after the first
/// has one. Otherwise a `*` starts a list item.
fn without_stars(lines: Vec<Line<'_>>) -> Vec<Line<'_>> {
    let starred = |l: &Line<'_>| l.is_blank() || l.text.trim_start().starts_with('*');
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
/// means what it does in Markdown. The first `opening` lines start after a
/// marker, not at a line's start, and lose all of theirs.
fn without_indent(lines: Vec<Line<'_>>, opening: usize) -> Vec<Line<'_>> {
    let shared = lines
        .iter()
        .skip(opening)
        .filter(|l| !l.is_blank())
        .map(|l| l.indent())
        .min()
        .unwrap_or(0);
    lines
        .into_iter()
        .enumerate()
        .map(|(i, l)| {
            let indent = if i < opening { l.indent() } else { shared };
            l.skip(indent.min(l.indent()))
        })
        .collect()
}

/// `comments` with line comments that read on from each other as one: on
/// lines next to each other, in the same column, with the same marker.
fn joined<'src>(source: &'src str, comments: Vec<Comment<'src>>) -> Vec<Comment<'src>> {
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

/// A documentation tag at the start of a line, such as `@returns`. One
/// indented by four spaces is in an example, such as a decorator.
static TAG: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^ {0,3}@([A-Za-z]\w*)").ok());

/// A field at the start of a line of a docstring: `:param name:`.
static FIELD: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^ {0,3}:[a-z]+(?:\s[^:]+)?:(?:\s|$)").ok());

/// The tags that name what they're about: `@param name Name of …` doesn't
/// repeat a word.
const NAMED_TAGS: &[&str] = &[
    "param",
    "arg",
    "argument",
    "property",
    "prop",
    "throws",
    "exception",
    "template",
    "typeParam",
];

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
    Regex::new(r"`+|\{@(?<tag>[A-Za-z]+)|<(?<end>/)?(?<element>[A-Za-z][A-Za-z0-9]*)(?:\s[^<>]*)?>")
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
    let dash = end + indent(&text[end..]);
    let is_dash = text[dash..]
        .strip_prefix('-')
        .is_some_and(|rest| rest.starts_with(char::is_whitespace));
    if is_dash { dash + 1 } else { end }
}

/// The length of the type and the name that `text`, which follows the tag
/// `name`, starts with.
fn tag_subject(name: &str, text: &str) -> usize {
    let start = indent(text);
    let group = enclosed(&text[start..], b'{', b'}');
    let is_inline_tag = text[start..].starts_with("{@");
    let typed = group
        .filter(|_| !is_inline_tag)
        .map_or(0, |len| start + len);
    if !NAMED_TAGS.contains(&name) {
        return typed;
    }
    let start = typed + indent(&text[typed..]);
    let len = group.filter(|_| is_inline_tag).unwrap_or_else(|| {
        // A name in brackets can have a default value, with spaces in it.
        let optional = enclosed(&text[start..], b'[', b']').unwrap_or(0);
        let rest = &text[start + optional..];
        optional + rest.find(char::is_whitespace).unwrap_or(rest.len())
    });
    start + len
}

/// Markdown put together from a comment, and where each byte of it is in
/// the source.
#[derive(Default)]
struct Text {
    text: String,
    map: OffsetMap,
}

impl Text {
    fn push(&mut self, line: Line<'_>) {
        self.text.push_str(line.text);
        self.map.extend(line.at, line.text.len());
    }

    /// Adds `text`, which stands for what's at `at`.
    fn insert(&mut self, text: &str, at: usize) {
        self.text.push_str(text);
        self.map.repeat(at, text.len());
    }

    /// Adds `line` and the line break after it.
    fn push_line(&mut self, line: Line<'_>) {
        self.push(line);
        self.insert("\n", line.end());
    }

    /// Whether what's next starts a paragraph.
    fn after_blank_line(&self) -> bool {
        self.text.ends_with("\n\n")
    }
}

/// Code in a comment, and what ends it.
#[derive(Clone, Copy)]
enum Code<'src> {
    /// In the source's own fence.
    Fence(&'src str),
    /// After `@example`, up to the next tag.
    Example,
    /// After `>>>`, up to a blank line.
    Doctest,
}

impl<'src> Line<'src> {
    /// The name of the tag it starts with, and the line after that.
    fn tag(self) -> Option<(&'src str, Line<'src>)> {
        let name = TAG.as_ref()?.captures(self.text)?.get(1)?;
        Some((name.as_str(), self.skip(name.end())))
    }

    fn is_doctest(self) -> bool {
        self.text
            .trim_start()
            .strip_prefix(">>>")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    }

    fn end(self) -> usize {
        self.at + self.text.len()
    }

    /// The line's first `n` bytes.
    fn until(self, n: usize) -> Line<'src> {
        Line {
            at: self.at,
            text: &self.text[..n],
        }
    }

    /// What's left of the line from source offset `at`, if that's in it.
    fn from(self, at: usize) -> Line<'src> {
        self.skip(at.saturating_sub(self.at).min(self.text.len()))
    }

    fn unindented(self) -> Line<'src> {
        self.skip(self.indent())
    }
}

impl<'src> Comment<'src> {
    /// The documentation tag that `line` starts with, and the line after
    /// it. In any other comment, an `@` is prose.
    fn tag(&self, line: Line<'src>) -> Option<(&'src str, Line<'src>)> {
        line.tag().filter(|_| self.dialect == Some(Dialect::Tagged))
    }

    /// What's after the docstring field that `line` starts with.
    fn field(&self, line: Line<'src>) -> Option<Line<'src>> {
        if self.dialect != Some(Dialect::Doctest) {
            return None;
        }
        let field = FIELD.as_ref()?.find(line.text)?;
        Some(line.skip(field.end()).unindented())
    }

    /// Its text as Markdown. Lines that are directives go to `directives`
    /// instead, and what a tag documents is a paragraph of its own. Code is
    /// as written, in a fence.
    fn text(&self, source: &str, directives: &mut Vec<Directive>) -> (String, OffsetMap) {
        let mut out = Text::default();
        let mut code: Option<Code<'_>> = None;
        // What's before this source offset isn't prose, and is dealt with.
        let mut done = 0;
        let mut after_blank = false;
        let mut indented = false;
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
            if self.dialect.is_none() {
                // A comment that's one line ends after its closing marker.
                let past = if self.lines.len() == 1 {
                    self.span.end
                } else {
                    end
                };
                if let Some(d) = control::parse(line.text, past, |i| line.at + i) {
                    directives.push(d);
                    line = line.skip(line.text.len());
                }
            }

            let ended = match code {
                None => false,
                Some(Code::Fence(open)) => {
                    if line.closes(open) {
                        code = None;
                    }
                    out.push_line(line);
                    continue;
                }
                Some(Code::Example) => self.tag(line).is_some(),
                Some(Code::Doctest) => line.is_blank(),
            };
            if ended {
                out.insert(FENCE, line.at);
                code = None;
            } else if code.is_none() && self.dialect == Some(Dialect::Doctest) && line.is_doctest()
            {
                out.insert("\n", line.at);
                out.insert(FENCE, line.at);
                code = Some(Code::Doctest);
            }
            if code.is_some() {
                out.push_line(line);
                continue;
            }

            indented =
                (line.indent() >= 4 || line.text.starts_with('\t')) && (after_blank || indented);
            after_blank = line.is_blank();
            if line.is_banner() {
                line = line.skip(line.text.len());
            }
            if let Some((name, rest)) = self.tag(line) {
                out.insert("\n", line.at);
                if self.is_code_after(name, i) {
                    out.insert(FENCE, line.at);
                    code = Some(Code::Example);
                    out.push_line(rest);
                    continue;
                }
                let arguments = source
                    .get(rest.at..self.end())
                    .map_or(0, |text| tag_arguments(name, text));
                done = rest.at + arguments;
                line = rest.from(done).unindented();
            } else if let Some(rest) = self.field(line) {
                out.insert("\n", line.at);
                line = rest;
            }
            if let Some(fence) = line.fence() {
                code = Some(Code::Fence(fence));
                out.push(line);
            } else if indented {
                out.push(line);
            } else {
                // Without its tags, HTML's indentation would make code.
                if self.dialect == Some(Dialect::Tagged) && out.after_blank_line() {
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
    fn prose(&self, source: &str, mut line: Line<'_>, out: &mut Text) -> usize {
        let pattern = MARKUP
            .as_ref()
            .filter(|_| self.dialect == Some(Dialect::Tagged));
        while let Some(found) = pattern.and_then(|re| re.captures(line.text)) {
            let Some(all) = found.get(0) else { break };
            let start = all.start();
            let at = line.at + start;
            let rest = source.get(at..self.end()).unwrap_or("");
            let (markup, len) = markup(&found, &line.text[start..], rest);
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

/// How something [`MARKUP`] finds reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Markup {
    /// As it's written.
    Written,
    /// As something hidden: code, or a reference.
    Hidden,
    /// As the end of a paragraph.
    Break,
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
    use super::super::tests::texts;
    use super::super::{Format, Scope, scan as scan_as};
    use super::*;

    fn prose(language: Language, src: &str) -> Vec<String> {
        let scanned = scan_as(Format::Code(language), src, Options::default());
        assert_eq!(scanned.problem, None);
        texts(&scanned.blocks)
            .into_iter()
            .map(|t| t.replace('\u{1A}', "#"))
            .collect()
    }

    #[test]
    fn languages_are_in_order_and_their_queries_compile() {
        for (i, language) in Language::all().enumerate() {
            assert_eq!(language as usize, i);
            assert!(language.query().is_ok(), "{:?}", language.query().err());
        }
        assert!(Language::all().is_sorted_by_key(Language::name));
    }

    #[test]
    fn line_comments_join() {
        let src = "// One\n// two.\n\n// Three.\nlet x = 1; // Four\nlet y = 1; // Five\n    // Six\n/// Seven\n// Eight\n";
        assert_eq!(
            prose(Language::Rust, src),
            [
                "One two.", "Three.", "Four", "Five", "Six", "Seven", "Eight"
            ]
        );
    }

    #[test]
    fn markers_in_strings_are_not_comments() {
        let src = "let url = \"// not a comment\"; // A comment\n";
        assert_eq!(prose(Language::Rust, src), ["A comment"]);
        assert_eq!(prose(Language::Python, "x = '# no'  # yes\n"), ["yes"]);
    }

    #[test]
    fn issues_point_at_the_source() {
        let src = "fn f() {\n    /// due to the\n    /// fact that\n    let x = 1;\n}\n";
        let blocks = scan_as(Format::Code(Language::Rust), src, Options::default()).blocks;
        assert_eq!(texts(&blocks), ["due to the fact that"]);
        assert_eq!(
            &src[blocks[0].source_range(src, 0..20)],
            "due to the\n    /// fact that"
        );
        assert_eq!(&src[blocks[0].source_range(src, 11..15)], "fact");
    }

    #[test]
    fn comments_are_markdown() {
        let src = "/// Makes a `Foo`, *not* a bar.\n///\n/// # Example\n///\n/// ```\n/// let utilize = 1;\n/// ```\n///\n///     let utilize = 2;\n///\n/// - one\n/// - two\n";
        assert_eq!(
            prose(Language::Rust, src),
            ["Makes a #, not a bar.", "Example", "one", "two"]
        );
        // A rule at the start isn't front matter.
        assert_eq!(
            prose(Language::Go, "// ---\n// Section\n// ---\n// Text\n"),
            ["Section", "Text"]
        );
        // Nor does a banner make a heading.
        let scanned = scan_as(
            Format::Code(Language::Clojure),
            ";;; We collapse.\n;;; =====\n",
            Options::default(),
        );
        assert_eq!(scanned.blocks[0].kind(), Scope::Paragraph);
    }

    #[test]
    fn block_comments() {
        let src = "/**\n * One\n * two.\n *\n *   Three\n */\n/* Four */\n/*\n  * a list\n  Five\n*/\n/***/\n/****** Six ******/\n";
        assert_eq!(
            prose(Language::Java, src),
            ["One two.", "Three", "Four", "a list Five", "Six"]
        );
        assert_eq!(
            prose(Language::Tsx, "const a = <b>{/* Seven */}</b>;\n"),
            ["Seven"]
        );
    }

    #[test]
    fn tags_are_not_prose() {
        let src = "/**\n * Adds.\n * @param {number} name Name of it\n * @param b - the other\n * @returns the sum\n * @internal\n */\n";
        assert_eq!(
            prose(Language::Javascript, src),
            ["Adds.", "Name of it", "the other", "the sum"]
        );
        let src = "def f(a):\n    \"\"\"Adds.\n\n    :param name: Name of it\n    :return: the sum\n    \"\"\"\n";
        assert_eq!(
            prose(Language::Python, src),
            ["Adds.", "Name of it", "the sum"]
        );
    }

    #[test]
    fn only_tagged_documentation_has_tags() {
        for (language, src) in [
            (
                Language::Python,
                "# Wrap it with\n# @property in order to cache it\n",
            ),
            (
                Language::Java,
                "// Wrap it with\n// @property in order to cache it\n",
            ),
            (
                Language::Rust,
                "/// Wrap it with\n/// @property in order to cache it\n",
            ),
        ] {
            assert_eq!(
                prose(language, src),
                ["Wrap it with @property in order to cache it"],
                "{language:?}"
            );
        }
        assert_eq!(
            prose(Language::Javascript, "// @TODO fix this\n"),
            ["@TODO fix this"]
        );
    }

    #[test]
    fn only_docstrings_have_fields() {
        let src = "# Set it to\n# :memory: in order to test\n";
        assert_eq!(
            prose(Language::Python, src),
            ["Set it to :memory: in order to test"]
        );
    }

    #[test]
    fn a_dash_before_a_description_is_not_a_list() {
        let src = "/**\n * @param b - the other\n * @param {{\n *   id: string,\n * }} c - one more\n * @returns {number} - the sum\n * @throws\n * - a list\n */\n";
        let blocks = scan_as(Format::Code(Language::Javascript), src, Options::default()).blocks;
        let found: Vec<(&str, Scope)> =
            blocks.iter().map(|b| (b.text.as_str(), b.kind())).collect();
        assert_eq!(
            found,
            [
                ("the other", Scope::Paragraph),
                ("one more", Scope::Paragraph),
                ("the sum", Scope::Paragraph),
                ("a list", Scope::List),
            ]
        );
    }

    #[test]
    fn any_whitespace_before_a_star() {
        for space in ["\u{a0}", "\u{3000}", " \u{a0}\t"] {
            let src = format!("/*\n{space}* Text\n{space}* more.\n */\n");
            assert_eq!(prose(Language::Java, &src), ["Text more."], "{space:?}");
        }
    }

    #[test]
    fn html_in_documentation() {
        let src = "/**\n * Adds.\n *\n * <p>We utilize\n * the sum.</p>\n * <ul>\n *     <li>One</li>\n *     <li>Two\n *         too\n * </ul>\n * Say <code>utilize</code> or <b>not</b>. <pre>{@code\n *   utilize();\n *\n *       @Override }</pre> End.\n */\n";
        assert_eq!(
            prose(Language::Java, src),
            [
                "Adds.",
                "We utilize the sum.",
                "One",
                "Two too",
                "Say # or #not#.",
                "End."
            ]
        );
        let blocks = scan_as(Format::Code(Language::Java), src, Options::default()).blocks;
        assert_eq!(&src[blocks[1].source_range(src, 3..14)], "utilize\n * the");
        // Markup in code is code, and an element with no end hides nothing.
        let src = "/**\n * Shows `<p>` and `{@code` <code>here.\n *\n *     <p>utilize</p>\n */\n";
        assert_eq!(prose(Language::Javascript, src), ["Shows # and # #here."]);
        // Only documentation has it.
        assert_eq!(
            prose(Language::Java, "// A {@code b} c\n"),
            ["A {@code b} c"]
        );
    }

    #[test]
    fn inline_tags_are_placeholders() {
        let src = "/**\n * Calls {@code utilize(() -> { x; })} once, as {@link\n * Foo#utilize\n * the method} does. {@code open\n * @return {@code true} if so\n * @throws {@link Foo} if not\n */\n";
        assert_eq!(
            prose(Language::Java, src),
            ["Calls # once, as # does. {@code open", "# if so", "if not"]
        );
    }

    #[test]
    fn types_nest() {
        let src = "/**\n * @param {{id: string}} name Name of it\n * @param {{\n *   id: {a: string},\n * }} other Other one\n * @returns {{a: {b: string}}} the sum\n * @param {open\n */\n";
        assert_eq!(
            prose(Language::Javascript, src),
            ["Name of it", "Other one", "the sum"]
        );
    }

    #[test]
    fn default_values_are_not_prose() {
        let src = "/**\n * @param {string} [msg=Please utilize this] The message\n * @param [list=[1, 2]] - the list\n * @param [name] Name of it\n * @param [open the rest\n * @throws [Foo](a.html) if not\n */\n";
        assert_eq!(
            prose(Language::Javascript, src),
            [
                "The message",
                "the list",
                "Name of it",
                "the rest",
                "if not"
            ]
        );
    }

    #[test]
    fn examples_are_code() {
        let js = "/**\n * Adds.\n * @param b - the other\n * @example\n * utilize(total);\n *\n * utilize(more);\n * @returns the sum\n * @example\n * Some prose:\n * ```\n * utilize(total);\n * ```\n */\n";
        let py = "def f():\n    \"\"\"Adds.\n\n    Example:\n        >>> utilize(1)\n        2\n\n    >>> utilize(2)\n    ... + 1\n    4\n\n    Text.\n    \"\"\"\n";
        assert_eq!(
            prose(Language::Typescript, js),
            ["Adds.", "the other", "the sum", "Some prose:"]
        );
        assert_eq!(prose(Language::Python, py), ["Adds.", "Example:", "Text."]);

        let options = Options {
            code_blocks: true,
            ..Options::default()
        };
        let blocks = scan_as(Format::Code(Language::Python), py, options).blocks;
        let code: Vec<&str> = blocks
            .iter()
            .filter(|b| b.kind() == Scope::Code)
            .map(|b| b.text.as_str())
            .collect();
        assert_eq!(code, [">>> utilize(1) 2", ">>> utilize(2) ... + 1 4"]);
    }

    #[test]
    fn annotations_in_examples_are_code() {
        let src = "def f():\n    \"\"\"Routes.\n\n        @app.route(\"/\")\n        def utilize():\n\n    Text.\n    \"\"\"\n";
        assert_eq!(prose(Language::Python, src), ["Routes.", "Text."]);
        let src = "/**\n * Text.\n *\n *     @Override\n *     void utilize() {}\n *\n * @return it\n */\n";
        assert_eq!(prose(Language::Java, src), ["Text.", "it"]);
    }

    #[test]
    fn fences_and_banners() {
        for (open, close) in [
            ("~~~", "~~~"),
            ("~~~ rust", "~~~"),
            ("~~~~ rust", "~~~~"),
            ("```", "```"),
        ] {
            let src =
                format!("/// One.\n/// {open}\n/// let utilize = 1;\n/// {close}\n/// Two.\n");
            assert_eq!(prose(Language::Rust, &src), ["One.", "Two."], "{open}");
        }
        assert_eq!(
            prose(
                Language::Go,
                "// ~~~~~~~~\n// Section\n// ~~~~~~~~\n// Text\n"
            ),
            ["Section", "Text"]
        );
        // What's in a fence is as written.
        let options = Options {
            code_blocks: true,
            ..Options::default()
        };
        let src = "/// ```\n/// @Override\n/// ----\n/// ```\n";
        let blocks = scan_as(Format::Code(Language::Rust), src, options).blocks;
        assert_eq!(texts(&blocks), ["@Override ----"]);
    }

    #[test]
    fn python_docstrings() {
        let src = "#!/usr/bin/env python\n# Comment\n\"\"\"Module.\n\n    Indented alike\n    here.\n\"\"\"\n\ndef f():\n    r'''A function.'''\n    x = \"\"\"not one\"\"\"\n    \"nor this\"\n\nclass A:\n    \"A class.\"\n";
        assert_eq!(
            prose(Language::Python, src),
            [
                "Comment",
                "Module.",
                "Indented alike here.",
                "A function.",
                "A class."
            ]
        );
    }

    #[test]
    fn clojure_docstrings() {
        let src = ";;; Header\n(ns a.b\n  \"The namespace.\"\n  (:require [c]))\n(mu/defn f :- :int\n  \"Says \\\"utilize\\\" to\n  you.\"\n  [x]\n  \"not one\")\n(defn- ^:private g \"Gee.\" [] 1)\n(def x \"value\")\n(def y \"Why.\" 2)\n(str \"a\" \"b\" 1)\n";
        assert_eq!(
            prose(Language::Clojure, src),
            [
                "Header",
                "The namespace.",
                "Says ######### to you.",
                "Gee.",
                "Why."
            ]
        );
    }

    #[test]
    fn clojure_strings_that_document_nothing() {
        let src = "(defmethod handle \"utilize\" [event] 1)\n(mu/defmethod handle :a [x] \"utilize\" x)\n(default-to x \"utilize\" 1)\n(defmulti handle \"Handles.\" :type)\n";
        assert_eq!(prose(Language::Clojure, src), ["Handles."]);
    }

    #[test]
    fn clojure_comments_between_forms() {
        // A comment or a discarded form after a value doesn't make it a
        // docstring.
        let src = "(def a \"utilize\" ; One\n)\n(def b \"utilize\" #_ 1)\n(mu/def c :- :string \"utilize\" ; Two\n)\n(mu/def d :- ; Three\n :string \"utilize\")\n";
        assert_eq!(prose(Language::Clojure, src), ["One", "Two", "Three"]);
        // Nor does one before a docstring hide it.
        let src = "(defn e ; One\n ; two\n #_ old \"Doc e.\" ; Three\n [x])\n(mu/defn f :- #_ :int :string ; Four\n \"Doc f.\" #_ 1 [x])\n(def g \"Doc g.\" #_ 1 ; Five\n 2)\n";
        assert_eq!(
            prose(Language::Clojure, src),
            [
                "One", "two", "Doc e.", "Three", "Four", "Doc f.", "Doc g.", "Five"
            ]
        );
    }

    #[test]
    fn directives() {
        let src = "// proserunner-disable a/b -- why\nx();\n/* proserunner-enable */ y();\n// Text\n// proserunner-disable-next-line\n// more\n/// proserunner-disable\n/** proserunner-disable */\n";
        let scanned = scan_as(Format::Code(Language::Javascript), src, Options::default());
        let actions: Vec<&str> = scanned
            .directives
            .iter()
            .map(|d| d.action.text.as_str())
            .collect();
        assert_eq!(actions, ["disable", "enable", "disable-next-line"]);
        assert_eq!(&src[scanned.directives[1].end..][..5], " y();");
        assert_eq!(
            &src[scanned.directives[2].end..],
            "\n// more\n/// proserunner-disable\n/** proserunner-disable */\n"
        );
        assert_eq!(
            texts(&scanned.blocks),
            ["Text", "more", "proserunner-disable", "proserunner-disable"]
        );
    }

    #[test]
    fn crlf_lines_and_broken_code() {
        assert_eq!(
            prose(Language::Go, "// One\r\n// two\r\nfunc {{{ ( // Three\r\n"),
            ["One two", "Three"]
        );
        assert_eq!(prose(Language::Go, "/* never closed"), Vec::<String>::new());
    }
}
