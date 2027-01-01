//! Comments in source code, through a parser for each language, so a `//`
//! in a string isn't one: `mesquite`, which is `tree-sitter` in Rust, and
//! for Clojure, [`clojure`]. Docstrings are comments too, in the languages
//! that have them.
//!
//! A comment's text is Markdown, which most documentation tools read it as:
//! `` `code` `` is a placeholder and an indented example is code. Its
//! markers, such as `//` and the `*` down the side of a block, aren't part
//! of it, and line comments on lines next to each other are one comment.
//! Inline control directives are comments, or lines of one, but not of
//! documentation, where one is an example. Instructions to other tools,
//! such as `//go:generate`, aren't prose, and each grammar's query leaves
//! them out.
//!
//! Documentation has a [`Dialect`]: what it holds besides Markdown, such
//! as `{@code …}` in Javadoc. [`Comment::text`] turns that into Markdown.
//!
//! [`Grammar`] is all there is to a language, except Clojure's parser.

use std::collections::HashSet;
use std::mem;
use std::ops::Range;
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use regex::{Captures, Match, Regex};
use tree_sitter::{Node, ParseOptions, Parser, Query, QueryCursor, QueryCursorOptions, Tree};

use super::control::{self, Directive};
use super::decoded::{enclosed, whitespace};
use super::offset_map::OffsetMap;
use super::piece::{Piece, Text};
use super::{Options, PLACEHOLDER, Scanned, clojure, html, markdown, text};
use crate::prose::ends_with_mark;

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
    /// HTML, inline tags such as `{@code …}`, and code after `@example`.
    Javadoc,
    /// What Javadoc has, except that a capitalized element, such as
    /// `<Dialog>`, is a component and not HTML.
    Jsdoc,
    /// What Python's docstrings have: fields such as `:param name:`, and
    /// examples, which start with `>>>`.
    Doctest,
}

impl Dialect {
    /// Whether it has tags, such as `@returns`, and HTML.
    fn is_tagged(self) -> bool {
        matches!(self, Dialect::Javadoc | Dialect::Jsdoc)
    }
}

/// What reading a language's comments takes.
struct Grammar {
    name: &'static str,
    /// Lowercase, without the dot.
    extensions: &'static [&'static str],
    syntax: Syntax,
    /// What starts a line comment.
    line: &'static str,
    /// What starts a comment that's documentation.
    doc: &'static [&'static str],
    /// What starts one that isn't, though it starts with one of `doc`.
    not_doc: &'static [&'static str],
    dialect: Dialect,
}

/// What finds a language's comments.
enum Syntax {
    Clojure,
    TreeSitter(TreeSitter),
}

struct TreeSitter {
    language: fn() -> tree_sitter::Language,
    /// Captures `@comment`, each comment with its markers, and `@doc`, each
    /// string, with its quotes, that's a docstring if [`is_docstring`] says
    /// so. `@code_above` is what the comment right above is code for.
    query: &'static str,
    /// `query`, compiled once a run.
    compiled: OnceLock<Result<Query, String>>,
}

impl Syntax {
    const fn tree_sitter(language: fn() -> tree_sitter::Language, query: &'static str) -> Self {
        Syntax::TreeSitter(TreeSitter {
            language,
            query,
            compiled: OnceLock::new(),
        })
    }
}

/// What starts documentation in languages with `//` and `/* */` comments.
const C_DOC: &[&str] = &["///", "//!", "/**", "/*!"];

/// What starts an ordinary comment in most of them, such as a banner.
const C_NOT_DOC: &[&str] = &["////", "/***"];

/// The comments of JavaScript and TypeScript, without those for linters,
/// formatters, compilers and bundlers.
const SCRIPT_COMMENT: &str = r##"
    ((comment) @comment
      (#not-match? @comment "^/[/*][*]*\\s*((eslint|oxlint|stylelint)-(disable|enable|env)\\b)")
      (#not-match? @comment "^/[/*][*]*\\s*(eslint\\s+[\"'@/a-z0-9-]+\\s*:)")
      (#not-match? @comment "^/[/*][*]*\\s*((prettier|oxfmt|biome|deno-lint|deno-fmt)-ignore)")
      (#not-match? @comment "^/[/*][*]*\\s*(tslint:|noinspection\\s|webpack[A-Z][A-Za-z]*:)")
      (#not-match? @comment "^/[/*][*]*\\s*((istanbul|c8|v8)\\s+ignore\\s)")
      (#not-match? @comment "^/[/*][*]*\\s*(@ts-(check|nocheck|ignore|expect-error)\\b)")
      (#not-match? @comment "^/[/*][*]*\\s*(@vite-ignore\\b|[$]Flow[A-Z])")
      (#not-match? @comment "^/[/*][*]*\\s*([#@]\\s*source(Mapping)?URL=|[#@]__[A-Z_]+__)"))
"##;

/// JavaScript, or a language that extends it, which has the same comments.
const fn script(
    name: &'static str,
    extensions: &'static [&'static str],
    language: fn() -> tree_sitter::Language,
) -> Grammar {
    Grammar {
        name,
        extensions,
        line: "//",
        doc: C_DOC,
        not_doc: C_NOT_DOC,
        dialect: Dialect::Jsdoc,
        syntax: Syntax::tree_sitter(language, SCRIPT_COMMENT),
    }
}

static CLOJURE: Grammar = Grammar {
    name: "clojure",
    extensions: &["clj", "cljs", "cljc", "bb"],
    line: ";",
    doc: &[],
    not_doc: &[],
    dialect: Dialect::Markdown,
    syntax: Syntax::Clojure,
};

static GO: Grammar = Grammar {
    name: "go",
    extensions: &["go"],
    line: "//",
    doc: &[],
    not_doc: &[],
    dialect: Dialect::Markdown,
    // The first two patterns are what `go doc` takes for directives, which
    // have no space after `//`. The comment above `import "C"` is C.
    syntax: Syntax::tree_sitter(
        || tree_sitter_go::LANGUAGE.into(),
        r##"
        ((comment) @comment
          (#not-match? @comment "^//[a-z0-9]+:[a-z0-9]")
          (#not-match? @comment "^//(line|extern|export) ")
          (#not-match? @comment "^//\\s*([+][a-z]|#nosec\\b)")
          (#not-match? @comment "^//\\s*nolint(:|\\s*(//|$))")
          (#not-match? @comment "^//\\s*(lint:(file-)?ignore|noinspection)\\s"))
        ((import_declaration (import_spec path: (_) @path)) @code_above
          (#eq? @path "\"C\""))
        ((import_spec_list (import_spec path: (_) @path) @code_above)
          (#eq? @path "\"C\""))
    "##,
    ),
};

static JAVA: Grammar = Grammar {
    name: "java",
    extensions: &["java"],
    line: "//",
    doc: C_DOC,
    // To Javadoc, `/***` starts documentation too.
    not_doc: &["////"],
    dialect: Dialect::Javadoc,
    syntax: Syntax::tree_sitter(
        || tree_sitter_java::LANGUAGE.into(),
        r##"
        ([(line_comment) (block_comment)] @comment
          (#not-match? @comment "^/[/*]\\s*((NOSONAR|NOPMD)\\b|noinspection\\s)")
          (#not-match? @comment "^/[/*]\\s*(CHECKSTYLE[.:]|checkstyle:|@formatter:|spotless:|[$]NON-NLS-)"))
    "##,
    ),
};

static JAVASCRIPT: Grammar = script("javascript", &["js", "jsx", "mjs", "cjs"], || {
    tree_sitter_javascript::LANGUAGE.into()
});

static PYTHON: Grammar = Grammar {
    name: "python",
    extensions: &["py", "pyi"],
    line: "#",
    doc: &[],
    not_doc: &[],
    dialect: Dialect::Doctest,
    syntax: Syntax::tree_sitter(
        || tree_sitter_python::LANGUAGE.into(),
        r##"
        ((comment) @comment
          (#not-match? @comment "^#+\\s*(type:\\s*ignore\\b|(noqa|NOQA|nosec)\\b)")
          (#not-match? @comment "^#+\\s*((pylint|pragma|mypy|pyright|ruff|flake8|isort|yapf):)")
          (#not-match? @comment "^#+\\s*(fmt:\\s*(off|on|skip)\\b|noinspection\\s|-[*]-)"))
        (expression_statement . (string) @doc .)
    "##,
    ),
};

static RUST: Grammar = Grammar {
    name: "rust",
    extensions: &["rs"],
    line: "//",
    doc: C_DOC,
    not_doc: C_NOT_DOC,
    dialect: Dialect::Markdown,
    syntax: Syntax::tree_sitter(
        || tree_sitter_rust::LANGUAGE.into(),
        "[(line_comment) (block_comment)] @comment",
    ),
};

static TSX: Grammar = script("tsx", &["tsx"], || tree_sitter_tsx::LANGUAGE.into());

static TYPESCRIPT: Grammar = script("typescript", &["ts", "mts", "cts"], || {
    tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
});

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
}

/// Whether `c` is in what starts a line comment, `///` and `//!` included,
/// in any language.
pub(super) fn is_line_marker(c: char) -> bool {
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

/// The longest to spend on finding one file's comments. Code that's broken
/// in some ways, such as thousands of brackets that never close, takes time
/// that grows with the square of its length, both to parse and to query. No
/// one shape or depth marks it, and valid code can nest as deep, so what's
/// limited is time. Files of several megabytes take a tenth of this.
const TIME_LIMIT: Duration = Duration::from_secs(2);

/// Why a file that takes longer than [`TIME_LIMIT`] isn't read.
fn too_slow() -> String {
    format!(
        "finding its comments took more than {} seconds",
        TIME_LIMIT.as_secs()
    )
}

/// What a parser finds: where each comment is, and each docstring, for
/// which the flag is set, in order.
type Found = Vec<(Range<usize>, bool)>;

/// The comments and docstrings of `source`, in order.
fn comments(language: Language, source: &str) -> Result<Vec<Comment<'_>>, String> {
    let grammar = language.grammar();
    let found = match &grammar.syntax {
        Syntax::Clojure => in_order(clojure::comments(source)?),
        Syntax::TreeSitter(syntax) => syntax.comments(source)?,
    };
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

fn in_order(mut found: Found) -> Found {
    found.sort_by_key(|(range, _)| (range.start, range.end));
    found.dedup();
    found
}

impl TreeSitter {
    fn query(&self) -> Result<&Query, String> {
        self.compiled
            .get_or_init(|| Query::new(&(self.language)(), self.query).map_err(|e| e.to_string()))
            .as_ref()
            .map_err(Clone::clone)
    }

    fn comments(&self, source: &str) -> Result<Found, String> {
        let deadline = Instant::now() + TIME_LIMIT;
        let tree = self.parse(source, deadline)?;
        self.find(source, &tree, deadline)
    }

    fn parse(&self, source: &str, deadline: Instant) -> Result<Tree, String> {
        let mut parser = Parser::new();
        parser
            .set_language(&(self.language)())
            .map_err(|e| e.to_string())?;
        let mut read = |at: usize, _| source.as_bytes().get(at..).unwrap_or_default();
        let mut is_late = |_: &_| Instant::now() >= deadline;
        let options = ParseOptions::new().progress_callback(&mut is_late);
        parser
            .parse_with_options(&mut read, None, Some(options))
            .ok_or_else(too_slow)
    }

    /// The comments and docstrings in `tree`, which is `source` parsed.
    fn find(&self, source: &str, tree: &Tree, deadline: Instant) -> Result<Found, String> {
        let query = self.query()?;
        let root = tree.root_node();
        let first = first_statement(root);

        let mut found = Found::new();
        let mut code = HashSet::new();
        let mut stopped = false;
        let mut is_late = |_: &_| {
            stopped = Instant::now() >= deadline;
            stopped
        };
        let options = QueryCursorOptions::new().progress_callback(&mut is_late);
        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches_with_options(query, root, source.as_bytes(), options);
        while let Some(m) = matches.next() {
            let captured = |name: &str| {
                let index = query.capture_index_for_name(name)?;
                m.nodes_for_capture_index(index).next()
            };
            found.extend(captured("comment").map(|node| (node.byte_range(), false)));
            found.extend(
                captured("doc")
                    .filter(|string| is_docstring(string, first))
                    .map(|node| (node.byte_range(), true)),
            );
            code.extend(captured("code_above").map(|node| node.start_byte()));
        }
        drop(matches);
        if stopped {
            return Err(too_slow());
        }
        let mut found = in_order(found);
        let code = with_comments_above(source, &found, code);
        found.retain(|(range, _)| !code.contains(&range.start));
        Ok(found)
    }
}

/// The first statement right inside `root`, after any comments.
fn first_statement(root: Node<'_>) -> Option<Node<'_>> {
    root.named_children(&mut root.walk())
        .find(|node| node.kind() != "comment")
}

/// Whether `string`, a statement of its own, comes first in a Python module,
/// whose first statement is `first`, or in a class or function. A query can
/// say so too, but takes milliseconds to compile, on every run.
fn is_docstring(string: &Node<'_>, first: Option<Node<'_>>) -> bool {
    let Some(statement) = string.parent() else {
        return false;
    };
    let Some(body) = statement.parent() else {
        return false;
    };
    match body.kind() {
        "module" => first == Some(statement),
        "block" => {
            statement.prev_named_sibling().is_none()
                && body.parent().is_some_and(|definition| {
                    matches!(
                        definition.kind(),
                        "class_definition" | "function_definition"
                    )
                })
        }
        _ => false,
    }
}

/// `code`, where code starts, with where the comments right above it do. Of
/// comments with no blank line between them, all are above it.
fn with_comments_above(
    source: &str,
    comments: &[(Range<usize>, bool)],
    mut code: HashSet<usize>,
) -> HashSet<usize> {
    if code.is_empty() {
        return code;
    }
    for (range, _) in comments.iter().rev() {
        let gap = source.get(range.end..).map_or(0, whitespace);
        let next = range.end + gap;
        if code.contains(&next) && source[range.end..next].matches('\n').count() <= 1 {
            code.insert(range.start);
        }
    }
    code
}

/// How far code is indented, in Markdown.
const CODE_INDENT: usize = 4;

/// A line of a comment's text, without its markers.
impl<'src> Piece<'src> {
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
        text::fence(self.text)
    }

    /// The fence that starts a code block after the markers of a list item,
    /// and how far the item's text is indented.
    fn item_fence(self) -> Option<(&'src str, usize)> {
        let markers = LIST_MARKERS.as_ref()?.find(self.text)?;
        let fence = text::fence(&self.text[markers.end()..])?;
        Some((fence, markers.end()))
    }

    /// The code that a fence on this line starts, if one does.
    fn opens_fence(self) -> Option<Code<'src>> {
        let indent = if self.is_indented() { CODE_INDENT } else { 0 };
        self.fence()
            .map(|fence| (fence, indent))
            .or_else(|| self.item_fence())
            .map(|(fence, indent)| Code::Fence(fence, indent))
    }

    /// Whether it ends the code block that `fence` started.
    fn closes(self, fence: &str) -> bool {
        let text = self.text.trim();
        text.starts_with(fence) && text.chars().all(|c| fence.starts_with(c))
    }

    fn is_doctest(self) -> bool {
        self.text
            .trim_start()
            .strip_prefix(">>>")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    }

    fn indent(self) -> usize {
        indent(self.text)
    }

    /// Whether it's indented enough to be code after a blank line.
    fn is_indented(self) -> bool {
        self.indent() >= CODE_INDENT || self.text.starts_with('\t')
    }

    fn unindented(self) -> Self {
        self.skip(self.indent())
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
    lines: Vec<Piece<'src>>,
}

/// The comment `text` at `at`, in `grammar`'s language. `None` for a `#!`
/// line, which is for the system.
fn comment<'src>(text: &'src str, at: usize, grammar: &Grammar) -> Option<Comment<'src>> {
    let span = at..at + text.len();
    let starts = |markers: &[&str]| markers.iter().any(|marker| text.starts_with(marker));
    let is_doc = starts(grammar.doc) && !starts(grammar.not_doc);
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
    let lines = without_indent(lines(body, at + start), 1);
    Some(Comment {
        span: at..at + text.len(),
        marker: None,
        dialect: Some(grammar.dialect),
        lines: match grammar.dialect {
            Dialect::Doctest => without_body_indent(lines),
            _ => lines,
        },
    })
}

fn lines(text: &str, at: usize) -> Vec<Piece<'_>> {
    let mut start = at;
    text.split('\n')
        .map(|line| {
            let at = start;
            start += line.len() + 1;
            Piece {
                at,
                text: line.trim_end(),
            }
        })
        .collect()
}

/// `lines` without the `*` down their side, when every line after the first
/// has one. Otherwise a `*` starts a list item.
fn without_stars(lines: Vec<Piece<'_>>) -> Vec<Piece<'_>> {
    let starred = |l: &Piece<'_>| l.is_blank() || l.text.trim_start().starts_with('*');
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
/// means what it does in Markdown. A tab isn't shared with a space: gofmt
/// writes `// Text` and `//\tcode`. The first `opening` lines start after a
/// marker, not at a line's start, and lose all of theirs.
fn without_indent(lines: Vec<Piece<'_>>, opening: usize) -> Vec<Piece<'_>> {
    let shared = lines
        .iter()
        .skip(opening)
        .filter(|l| !l.is_blank())
        .map(|l| &l.text[..l.indent()])
        .reduce(shared_start)
        .map_or(0, str::len);
    lines
        .into_iter()
        .enumerate()
        .map(|(i, l)| {
            let indent = if i < opening { l.indent() } else { shared };
            l.skip(indent.min(l.indent()))
        })
        .collect()
}

/// What two runs of spaces and tabs both start with.
fn shared_start<'a>(a: &'a str, b: &str) -> &'a str {
    let len = a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count();
    &a[..len]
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
/// indented by four spaces is in an example, such as a decorator. A scoped
/// package, such as `@babel/core`, matches without a name.
static TAG: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^ {0,3}@(?:[\w.-]+/|([A-Za-z]\w*))").ok());

/// A field at the start of a line of a docstring: `:param name:`.
static FIELD: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^ {0,3}:[a-z]+(?:\s[^:]+)?:(?:\s|$)").ok());

/// The markers of the list items that start on a line: `- `, or `1. - `.
/// After more than four spaces, an item's text is code.
static LIST_MARKERS: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\s*(?:(?:[-*+]|[0-9]{1,9}[.)]) {1,4})+").ok());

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
fn without_body_indent(lines: Vec<Piece<'_>>) -> Vec<Piece<'_>> {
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
    let start = typed + indent(&text[typed..]);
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

/// Code in a comment, and what ends it.
#[derive(Clone, Copy)]
enum Code<'src> {
    /// In the source's own fence. It can end early, at a line indented less
    /// than this: a fence in a list item ends with the item, and one that's
    /// indented as code is, with the indentation.
    Fence(&'src str, usize),
    /// After `@example`, up to the next tag.
    Example,
    /// After `>>>`, up to a blank line.
    Doctest,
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

            indented = line.is_indented() && (after_blank || indented);
            // One in a code block is an example.
            if !indented && let Some(directive) = self.directive(i) {
                directives.push(directive);
                line = line.skip(line.text.len());
            }
            after_blank = line.is_blank();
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
    use std::iter;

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
    fn languages_are_by_name_and_their_queries_compile() {
        for language in Language::all() {
            if let Syntax::TreeSitter(syntax) = &language.grammar().syntax {
                assert_eq!(syntax.query().err(), None);
            }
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
    fn a_tab_after_a_marker_is_code_next_to_spaces() {
        for src in [
            "// Usage:\n//\n//\tutilize(x)\n//\n// Text.\n",
            "// Usage:\n//\n// \tutilize(x)\n//\n// Text.\n",
            "/*\n Usage:\n\n\tutilize(x)\n\n Text.\n*/\n",
        ] {
            assert_eq!(prose(Language::Go, src), ["Usage:", "Text."], "{src}");
        }
        // Indentation that every line has is no sign of code.
        assert_eq!(
            prose(Language::Go, "//\tOne\n//\n//\tTwo\n"),
            ["One", "Two"]
        );
        // What's at the start of a line is still found after a space.
        let src = "// proserunner-disable\n// =====\n// Text\n//\n//\tutilize(x)\n";
        let scanned = scan_as(Format::Code(Language::Go), src, Options::default());
        assert_eq!(scanned.directives.len(), 1);
        assert_eq!(texts(&scanned.blocks), ["Text"]);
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
    fn self_closing_html_splits_paragraphs() {
        for tag in ["<p>", "<p/>", "<p />", "<hr/>", "<P/>"] {
            let src = format!("/**\n * Adds.\n * {tag}\n * We utilize it.\n */\n");
            assert_eq!(
                prose(Language::Java, &src),
                ["Adds.", "We utilize it."],
                "{tag}"
            );
        }
        let src = "/**\n * <Dialog/>\n * We utilize it.\n */\n";
        assert_eq!(prose(Language::Tsx, src), ["# We utilize it."]);
    }

    #[test]
    fn components_and_types_are_not_html() {
        for language in [Language::Javascript, Language::Tsx, Language::Typescript] {
            for (src, text) in [
                ("Due to <Dialog> the fact.", "Due to # the fact."),
                ("Due to\n * <Dialog> the fact.", "Due to # the fact."),
                ("The <Form id=\"a\">big</Form> one.", "The #big# one."),
                (
                    "Wraps a Component<P> in order.",
                    "Wraps a Component# in order.",
                ),
                ("Shows <Code>it</Code> here.", "Shows #it# here."),
            ] {
                let src = format!("/**\n * {src}\n */\n");
                assert_eq!(prose(language, &src), [text], "{language:?}: {src}");
            }
            assert_eq!(prose(language, "/** One<p>Two</p> */\n"), ["One", "Two"]);
        }
        // Javadoc's HTML can be in uppercase, but not after an identifier.
        let src = "/**\n * A List<P> of it.\n * <P>Two</P>\n * <PRE>utilize</PRE>\n */\n";
        assert_eq!(prose(Language::Java, src), ["A List# of it.", "Two"]);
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
    fn an_indented_fence_ends_with_its_indentation() {
        let src = "// Write:\n//\n//     ```\n//\n// proserunner-disable a/b\n// We go.\n";
        let scanned = scan_as(Format::Code(Language::Rust), src, Options::default());
        assert_eq!(texts(&scanned.blocks), ["Write:", "We go."]);
        assert_eq!(scanned.directives.len(), 1);

        let src = "/**\n * Write:\n *\n *     ```\n *\n * @param name The name.\n */\n";
        assert_eq!(prose(Language::Javascript, src), ["Write:", "The name."]);

        // In a list item it's a fence, and what's in it is as written.
        let src = "/**\n * - One:\n *\n *     ```\n *     let x;\n *\n *     @Tag some code\n *     ```\n *\n * Two.\n */\n";
        assert_eq!(prose(Language::Javascript, src), ["One:", "Two."]);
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
    fn a_clojure_namespace_defines_nothing() {
        let src = "(deferred/success! result \"utilize\" executor)\n(default-schema/defn f \"Doc f.\" [x])\n";
        assert_eq!(prose(Language::Clojure, src), ["Doc f."]);
    }

    #[test]
    fn clojure_words_that_start_with_def_define_nothing() {
        for name in [
            "defer",
            "deferred",
            "d/deferred",
            "defer-to",
            "deflate",
            "default-to",
        ] {
            let src = format!("({name} result \"utilize\" executor)\n");
            assert_eq!(prose(Language::Clojure, &src), [""; 0], "{name}");
        }
        for name in [
            "defendpoint",
            "deferror",
            "def*",
            "defn-spec",
            "defprotocol+",
        ] {
            let src = format!("({name} f \"Doc f.\" [x])\n");
            assert_eq!(prose(Language::Clojure, &src), ["Doc f."], "{name}");
        }
    }

    #[test]
    fn instructions_to_tools_are_not_prose() {
        for (language, instructions) in [
            (
                Language::Go,
                &[
                    "//go:generate stringer -type=Pill",
                    "//go:linkname now now",
                    "//line foo.go:10",
                    "//export Sum",
                    "//nolint",
                    "//nolint:errcheck // why",
                    "// +build linux",
                    "// +kubebuilder:object:root=true",
                    "// #nosec G101",
                    "//lint:ignore SA1000 why",
                ][..],
            ),
            (
                Language::Java,
                &[
                    "//noinspection unchecked",
                    "// NOSONAR",
                    "// CHECKSTYLE:OFF",
                    "// @formatter:off",
                    "//$NON-NLS-1$",
                ],
            ),
            (
                Language::Javascript,
                &[
                    "// eslint-disable-next-line no-console -- why",
                    "/* eslint-disable */",
                    "/* eslint no-console: \"error\" */",
                    "// prettier-ignore",
                    "/* istanbul ignore next */",
                    "/* webpackChunkName: \"a\" */",
                    "//# sourceMappingURL=a.js.map",
                    "/* @__PURE__ */",
                ],
            ),
            (Language::Tsx, &["// @ts-expect-error why", "// @ts-ignore"]),
            (Language::Typescript, &["// @ts-nocheck"]),
            (
                Language::Python,
                &[
                    "# type: ignore[attr-defined]",
                    "# noqa: E501",
                    "# NOQA",
                    "# pylint: disable=invalid-name",
                    "# pragma: no cover",
                    "# fmt: off",
                    "# -*- coding: utf-8 -*-",
                ],
            ),
        ] {
            for instruction in instructions {
                assert_eq!(prose(language, instruction), [""; 0], "{instruction}");
            }
        }
    }

    #[test]
    fn prose_that_resembles_an_instruction_is_checked() {
        for (language, src, text) in [
            (Language::Go, "// note:this is prose", "note:this is prose"),
            (Language::Go, "// line by line", "line by line"),
            (
                Language::Go,
                "// nolint is a comment",
                "nolint is a comment",
            ),
            (Language::Javascript, "// eslint is slow", "eslint is slow"),
            (
                Language::Javascript,
                "// eslint-disabled code",
                "eslint-disabled code",
            ),
            (Language::Python, "# type: the kind", "type: the kind"),
            (Language::Python, "# format: a string", "format: a string"),
        ] {
            assert_eq!(prose(language, src), [text]);
        }
    }

    #[test]
    fn an_instruction_does_not_join_the_comment_above() {
        let src = "// Now is the time.\n//go:linkname now now\nfunc now()\n";
        assert_eq!(prose(Language::Go, src), ["Now is the time."]);
    }

    #[test]
    fn a_cgo_preamble_is_code() {
        for (src, expected) in [
            (
                "// Text\n\n// #include <a.h>\n// int utilize;\nimport \"C\"\n",
                vec!["Text"],
            ),
            ("/*\nint utilize;\n*/\nimport \"C\" // Why\n", vec!["Why"]),
            ("// int a;\n/* int b; */\nimport \"C\"\n", vec![]),
            (
                "import (\n\t// Text\n\t\"fmt\"\n\t// int utilize;\n\t\"C\"\n)\n",
                vec!["Text"],
            ),
            // A blank line ends a preamble, and other imports have none.
            ("// Text\n\nimport \"C\"\n", vec!["Text"]),
            ("// Text\nimport \"fmt\"\n", vec!["Text"]),
        ] {
            let src = format!("package a\n\n{src}");
            assert_eq!(prose(Language::Go, &src), expected, "{src}");
        }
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
    fn a_clojure_regex_is_not_a_docstring_and_a_discarded_form_has_one() {
        let src = "(def a #\"utilize\" 1)\n#_(defn b \"Doc b.\" [x])\n#?(:clj (defn c \"Doc c.\" [x]))\n(def d \\\" \\; 1) ; One\n";
        assert_eq!(prose(Language::Clojure, src), ["Doc b.", "Doc c.", "One"]);
    }

    #[test]
    fn clojure_that_does_not_close_keeps_its_comments() {
        let src = "; One\n(defn f \"Doc f.\" [x]\n; Two\n";
        assert_eq!(prose(Language::Clojure, src), ["One", "Doc f.", "Two"]);
    }

    #[test]
    fn deep_nesting_does_not_overflow_the_stack() {
        for language in Language::all() {
            for open in [
                "(", "[", "{", "'", "#_", "^", "@", "!", "-", "<a>", "/*", "f(", "if x {",
            ] {
                let src = open.repeat(1_000);
                scan(language, &src, Options::default());
            }
        }
    }

    #[test]
    fn parsing_and_querying_stop_at_the_deadline() {
        let Syntax::TreeSitter(python) = &PYTHON.syntax else {
            panic!("no grammar");
        };
        let src = "x = 1  # One\n".repeat(1_000);
        let past = Instant::now();
        let later = past + Duration::from_secs(600);
        assert_eq!(python.parse(&src, past).err(), Some(too_slow()));
        let tree = python.parse(&src, later).unwrap();
        assert_eq!(python.find(&src, &tree, past), Err(too_slow()));
        assert_eq!(python.find(&src, &tree, later).unwrap().len(), 1_000);
    }

    #[test]
    fn only_a_modules_first_statement_is_its_docstring() {
        let src = "# One\n\n# Two\n\n\"Three\"\n\"utilize\"\n# Four\n";
        assert_eq!(
            prose(Language::Python, src),
            ["One", "Two", "Three", "Four"]
        );
        assert_eq!(
            prose(Language::Python, "# One\nx = 1\n\"utilize\"\n"),
            ["One"]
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
    fn what_documentation_starts_with_depends_on_the_language() {
        let directives = |language, open: &str, close: &str| {
            let src = format!("{open} proserunner-disable{close}\n");
            scan_as(Format::Code(language), &src, Options::default())
                .directives
                .len()
        };
        for (language, line, block, starred) in [
            (Language::Go, 1, 1, 1),
            (Language::Java, 0, 0, 0),
            (Language::Javascript, 0, 0, 1),
            (Language::Rust, 0, 0, 1),
            (Language::Tsx, 0, 0, 1),
            (Language::Typescript, 0, 0, 1),
        ] {
            assert_eq!(directives(language, "///", ""), line, "{language:?}");
            assert_eq!(directives(language, "/**", " */"), block, "{language:?}");
            assert_eq!(directives(language, "/***", " */"), starred, "{language:?}");
            assert_eq!(directives(language, "////", ""), 1, "{language:?}");
        }
    }

    #[test]
    fn a_directive_in_a_code_block_is_an_example() {
        let scan = |src: &str| scan_as(Format::Code(Language::Rust), src, Options::default());
        for src in [
            "// Write:\n// ```\n// proserunner-disable\n// ```\n// Text\n",
            "// Write:\n// ~~~\n// proserunner-disable hedging\n// ~~~\n// Text\n",
            "// Write:\n//\n//     proserunner-disable\n//     proserunner-enable\n//\n// Text\n",
            "/*\n * Write:\n *\n *     proserunner-disable\n *\n * Text\n */\n",
        ] {
            let scanned = scan(src);
            assert!(scanned.directives.is_empty(), "{src}");
            assert_eq!(texts(&scanned.blocks), ["Write:", "Text"], "{src}");
        }

        // One after the code is a directive, and so is one whose comment is
        // indented as a whole.
        for src in [
            "// ```\n// code\n// ```\n// proserunner-disable\n",
            "// Text\n//\n//     code\n//\n// proserunner-disable\n",
            "/*\n\n        proserunner-disable\n*/\n",
        ] {
            assert_eq!(scan(src).directives.len(), 1, "{src}");
        }
    }

    #[test]
    fn a_fence_on_a_list_items_line_ends() {
        for open in ["- ```", "* ~~~", "1. ```rust", "- - ```"] {
            let fence = if open.contains('~') { "~~~" } else { "```" };
            let indent = " ".repeat(open.find(fence).unwrap());
            // The fence can close, or end with its item.
            for close in [format!("// {indent}{fence}\n"), String::new()] {
                let src = format!(
                    "// {open}\n// {indent}let utilize = 1;\n//\n// {indent}proserunner-disable\n{close}//\n// proserunner-disable a/b\n// Text\n"
                );
                let scanned = scan_as(Format::Code(Language::Rust), &src, Options::default());
                assert_eq!(scanned.directives.len(), 1, "{src}");
                assert_eq!(texts(&scanned.blocks), ["Text"], "{src}");
            }
        }
        let src = "/**\n * - ```\n *   let x = 1;\n *   ```\n *\n * @param {string} name Name of it\n */\n";
        assert_eq!(prose(Language::Javascript, src), ["Name of it"]);
    }

    #[test]
    fn a_sentence_that_wraps_before_a_directives_name_is_prose() {
        let scan = |src: &str| scan_as(Format::Code(Language::Rust), src, Options::default());
        let scanned = scan("// To turn a rule off, write\n// proserunner-disable to the end.\n");
        assert!(scanned.directives.is_empty());
        assert_eq!(
            texts(&scanned.blocks),
            ["To turn a rule off, write proserunner-disable to the end."]
        );

        // Where no sentence goes on, or every word could be an id, a
        // mistake is still a directive, so that it's reported.
        for src in [
            "// proserunner-disable hedging\n",
            "// Why.\n// proserunner-disable hedging\n",
            "// Why:\n// proserunner-disable hedging\n",
            "// Text\n//\n// proserunner-disable hedging\n",
            "// =====\n// proserunner-disable hedging\n",
            "// Text\n// proserunner-disable default/hedgin -- why\n",
            "// Text\n// proserunner-disabel\n",
        ] {
            assert_eq!(scan(src).directives.len(), 1, "{src}");
        }
        let src = "// proserunner-disable a/b\n// proserunner-enable hedging\n";
        assert_eq!(scan(src).directives.len(), 2);
    }

    #[test]
    fn crlf_lines_and_broken_code() {
        assert_eq!(
            prose(Language::Go, "// One\r\n// two\r\nfunc {{{ ( // Three\r\n"),
            ["One two", "Three"]
        );
        assert_eq!(prose(Language::Go, "/* never closed"), Vec::<String>::new());
    }

    #[test]
    fn a_type_is_all_that_throws_names() {
        let src = "/**\n * @throws {TypeError} Utilize a string\n * @exception {A} - why\n * @throws IOException if not\n * @extends {Base} More of it\n */\n";
        assert_eq!(
            prose(Language::Javascript, src),
            ["Utilize a string", "why", "if not", "More of it"]
        );
    }

    #[test]
    fn identifiers_after_tags_are_not_prose() {
        for tag in [
            "@callback utilize",
            "@typedef {Object} utilize",
            "@memberof utilize",
            "@name utilize",
            "@fires Foo#utilize",
            "@see utilize",
            "@see Foo#utilize",
            "@see #utilize(int, String)",
        ] {
            let src = format!("/**\n * {tag}\n */\n");
            assert_eq!(
                prose(Language::Javascript, &src),
                Vec::<String>::new(),
                "{tag}"
            );
        }
    }

    #[test]
    fn what_see_says_is_prose() {
        let src = "/**\n * @see Foo#utilize(int, String) the method\n * @see Utilize the guide.\n * @see <a href=\"x.html\">The spec</a>\n * @see \"The book\"\n * @see {@link Foo} for more\n */\n";
        assert_eq!(
            prose(Language::Java, src),
            [
                "the method",
                "Utilize the guide.",
                "#The spec#",
                "##########",
                "# for more"
            ]
        );
    }

    #[test]
    fn clojure_forms_with_no_value_can_end_with_a_docstring() {
        let src = "(ns a.b \"The namespace.\")\n(defprotocol P \"The protocol.\")\n(clojure.core/ns c \"Another.\")\n(defonce x \"value\")\n";
        assert_eq!(
            prose(Language::Clojure, src),
            ["The namespace.", "The protocol.", "Another."]
        );
    }

    #[test]
    fn clojure_protocol_methods_have_docstrings() {
        let src = "(defprotocol P\n \"The protocol.\"\n :extend-via-metadata true\n (a [this] [this b] \"Doc a.\")\n (^String b [this] \"Doc b.\" #_ 1)\n (c [this]))\n(clojure.core/defprotocol Q (d [this] \"Doc d.\"))\n(definterface R (e [this] \"utilize\"))\n";
        assert_eq!(
            prose(Language::Clojure, src),
            ["The protocol.", "Doc a.", "Doc b.", "Doc d."]
        );
    }

    #[test]
    fn stacked_clojure_discards_each_discard_a_form() {
        let src = "(def a \"utilize\" #_ #_ old 1)\n(defn b #_ #_ :old 1 \"Doc b.\" [x])\n(defn c #_ #_ 1 #_ 2 3 \"Doc c.\" [x])\n(defn d #_ #_ #_ 1 2 3 \"Doc d.\" [x])\n";
        assert_eq!(
            prose(Language::Clojure, src),
            ["Doc b.", "Doc c.", "Doc d."]
        );
    }

    #[test]
    fn a_directive_that_ends_a_block_comment_ends_with_it() {
        let end = |src: &str| {
            scan_as(Format::Code(Language::Javascript), src, Options::default()).directives[0].end
        };
        let src = "/*\n * Why.\n * proserunner-disable-next-line\n *\n */\n// Text\n";
        assert_eq!(&src[end(src)..], "\n// Text\n");
        // Text after it in the comment is what it's for.
        let src = "/*\n * proserunner-disable-next-line\n * Text\n */\n";
        assert_eq!(&src[end(src)..], "\n * Text\n */\n");
        // A line comment's next line is the one below it.
        let src = "// proserunner-disable-next-line\n//\n// Text\n";
        assert_eq!(&src[end(src)..], "\n//\n// Text\n");
    }

    #[test]
    fn indented_docstring_sections_are_prose() {
        let docstring = |body: &str| format!("def f():\n    \"\"\"Adds.\n\n{body}\n    \"\"\"\n");
        for (body, expected) in [
            (
                "    Note:\n        One.\n\n        Two.\n\n            code()\n\n    Three.",
                vec!["Note: One.", "Two.", "Three."],
            ),
            (
                "    .. note::\n\n        One.\n\n        .. code-block:: python\n\n            code()\n\n    Two.",
                vec![".. note::", "One.", ".. code-block:: python", "Two."],
            ),
            (
                "    Args:\n        a: One.\n\n            Two.\n\n        **b (dict[str, int], optional): Three.",
                vec![
                    "Args:",
                    "a: One.",
                    "Two.",
                    "**b (dict[str, int], optional): Three.",
                ],
            ),
            (
                "    Args:\n        a: Such as:\n\n            code()\n\n        b: Two.",
                vec!["Args:", "a: Such as:", "b: Two."],
            ),
            (
                "    Args:\n        src: Where to read, or\n            None for dst\n        dst: Where to write",
                vec![
                    "Args:",
                    "src: Where to read, or None for dst",
                    "dst: Where to write",
                ],
            ),
            (
                "    :param a: One.\n\n        Two.\n    :return: Three.",
                vec!["One.", "Two.", "Three."],
            ),
            ("    Usage:\n\n        code()", vec!["Usage:"]),
        ] {
            let expected: Vec<&str> = iter::once("Adds.").chain(expected).collect();
            assert_eq!(
                prose(Language::Python, &docstring(body)),
                expected,
                "{body}"
            );
        }
        // Only a docstring has them.
        assert_eq!(
            prose(Language::Python, "# Note:\n#\n#     code()\n"),
            ["Note:"]
        );
    }

    #[test]
    fn a_scoped_package_is_not_a_tag() {
        for package in ["@babel/core", "@example/pkg", "@my-org/pkg"] {
            let src = format!("/**\n * This needs\n * {package} in order to run.\n */\n");
            let expected = format!("This needs {package} in order to run.");
            assert_eq!(prose(Language::Javascript, &src), [expected]);
        }
        let src = "/**\n * Adds.\n * @returns: a/b\n * @throws{Foo} why\n */\n";
        assert_eq!(prose(Language::Javascript, src), ["Adds.", ": a/b", "why"]);
    }

    #[test]
    fn a_documented_default_is_not_prose() {
        for tag in [
            "@default utilize",
            "@default \"utilize this\"",
            "@defaultValue `a` utilize",
            "@defaultvalue {a: 1} utilize",
            "@default [\n *   utilize,\n * ]",
            "@default {\n *   a: utilize,\n * }",
        ] {
            let src = format!("/**\n * One.\n * {tag}\n * Two.\n */\n");
            assert_eq!(prose(Language::Typescript, &src), ["One.", "Two."], "{tag}");
        }
        assert_eq!(
            prose(Language::Typescript, "/** @default utilize */\n"),
            Vec::<String>::new()
        );
    }
}
