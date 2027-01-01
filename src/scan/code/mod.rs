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
//! as `{@code …}` in Javadoc. `docs` turns that into Markdown.
//!
//! [`Grammar`] is all there is to a language, except Clojure's parser.
//! `find` gets a file's comments from its parser, `comment` makes lines of
//! each, and `docs` makes Markdown of the lines.

mod comment;
mod docs;
mod find;

use std::sync::OnceLock;

use tree_sitter::Query;

use super::{Options, Scanned, markdown};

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
    let comments = match find::comments(language, source) {
        Ok(comments) => comments,
        Err(why) => return Scanned::unread(why),
    };
    let mut directives = Vec::new();
    let mut blocks = Vec::new();
    for comment in comment::joined(source, comments) {
        let (text, map) = comment.text(source, &mut directives);
        let scanned = markdown::fragment(&text, options);
        blocks.extend(scanned.into_blocks_through(&map));
    }
    Scanned::new(blocks, directives)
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
