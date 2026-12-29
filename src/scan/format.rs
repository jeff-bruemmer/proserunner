//! Document formats: what config and `--stdin-format` call each one, the
//! extensions it claims, and its scanner.

use std::path::Path;

use super::code::{self, Language};
use super::{Options, Scanned, asciidoc, html, markdown, mdx, org, text, typst};

/// What a document is written in, which decides how it's scanned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Format {
    /// CommonMark, with tables, footnotes and front matter.
    Markdown,
    /// MDX: Markdown with JSX, ESM and expressions.
    Mdx,
    /// Emacs Org mode.
    Org,
    /// Plain text: paragraphs separated by blank lines.
    Text,
    /// HTML.
    Html,
    /// AsciiDoc.
    Asciidoc,
    /// Typst.
    Typst,
    /// Source code, whose comments are prose.
    Code(Language),
}

impl Format {
    /// Every format, in the order `--stdin-format` lists them. A new one
    /// is a variant, an entry here, and an arm in each `match` below.
    pub fn all() -> impl Iterator<Item = Format> {
        [
            Format::Markdown,
            Format::Mdx,
            Format::Org,
            Format::Text,
            Format::Html,
            Format::Asciidoc,
            Format::Typst,
        ]
        .into_iter()
        .chain(Language::all().map(Format::Code))
    }

    /// What config and `--stdin-format` call it.
    pub fn name(self) -> &'static str {
        match self {
            Format::Markdown => "markdown",
            Format::Mdx => "mdx",
            Format::Org => "org",
            Format::Text => "text",
            Format::Html => "html",
            Format::Asciidoc => "asciidoc",
            Format::Typst => "typst",
            Format::Code(language) => language.name(),
        }
    }

    /// The extensions it claims: lowercase, without the dot.
    fn own_extensions(self) -> &'static [&'static str] {
        match self {
            Format::Markdown => &["md", "markdown"],
            Format::Mdx => &["mdx"],
            Format::Org => &["org"],
            Format::Text => &["txt"],
            Format::Html => &["html", "htm", "xhtml"],
            Format::Asciidoc => &["adoc", "asciidoc"],
            Format::Typst => &["typ"],
            Format::Code(language) => language.extensions(),
        }
    }

    /// The format for a file name, or `None` if proserunner doesn't check
    /// that kind of file. Extensions are case-insensitive.
    pub fn of(path: &Path) -> Option<Format> {
        let ext = path.extension()?.to_str()?;
        Format::all().find(|f| {
            f.own_extensions()
                .iter()
                .any(|e| e.eq_ignore_ascii_case(ext))
        })
    }

    /// Whether it's source code, of which only comments are prose.
    pub fn is_code(self) -> bool {
        matches!(self, Format::Code(_))
    }

    /// The format called `name` in config and on the command line.
    pub fn named(name: &str) -> Option<Format> {
        Format::all().find(|f| f.name() == name)
    }

    /// Every extension proserunner reads without config, in
    /// [`Format::all`] order.
    pub fn extensions() -> impl Iterator<Item = &'static str> {
        Format::all().flat_map(|f| f.own_extensions().iter().copied())
    }

    /// Scans `source`, which has no byte order mark, without masking.
    pub(super) fn scan(self, source: &str, options: Options<'_>) -> Scanned {
        match self {
            Format::Markdown => markdown::scan(source, options),
            Format::Mdx => mdx::scan(source, options),
            Format::Org => org::scan(source, options),
            Format::Text => text::scan(source, options),
            Format::Html => html::scan(source, options),
            Format::Asciidoc => asciidoc::scan(source, options),
            Format::Typst => typst::scan(source, options),
            Format::Code(language) => code::scan(language, source, options),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_by_extension() {
        assert_eq!(Format::of(Path::new("a/README.MD")), Some(Format::Markdown));
        assert_eq!(Format::of(Path::new("page.mdx")), Some(Format::Mdx));
        assert_eq!(Format::of(Path::new("notes.txt")), Some(Format::Text));
        assert_eq!(Format::of(Path::new("todo.org")), Some(Format::Org));
        assert_eq!(Format::of(Path::new("site/index.htm")), Some(Format::Html));
        assert_eq!(Format::of(Path::new("guide.adoc")), Some(Format::Asciidoc));
        assert_eq!(Format::of(Path::new("paper.typ")), Some(Format::Typst));
        assert_eq!(Format::of(Path::new("paper.tex")), None);
        assert_eq!(Format::of(Path::new("Makefile")), None);
        assert_eq!(
            Format::of(Path::new("src/Main.TSX")),
            Some(Format::Code(Language::Tsx))
        );
    }

    #[test]
    fn formats_by_name() {
        for format in Format::all() {
            assert_eq!(Format::named(format.name()), Some(format));
        }
        assert_eq!(Format::named("markdown"), Some(Format::Markdown));
        assert_eq!(Format::named("md"), None);
        assert_eq!(Format::named("rust"), Some(Format::Code(Language::Rust)));
        let extensions: Vec<_> = Format::all()
            .filter(|f| !f.is_code())
            .flat_map(|f| f.own_extensions())
            .copied()
            .collect();
        assert_eq!(
            extensions,
            [
                "md", "markdown", "mdx", "org", "txt", "html", "htm", "xhtml", "adoc", "asciidoc",
                "typ"
            ]
        );
    }
}
