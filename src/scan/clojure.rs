//! Where a Clojure file's comments and docstrings are, through `lispexp`.

use std::ops::Range;
use std::sync::LazyLock;

use lispexp::{Datum, DatumKind, Delim, Options, Prefix, TokenKind};
use regex::Regex;

/// What defines a name. Only what's after the namespace counts:
/// `deferred/chain` defines nothing.
static DEFINER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^([^/]*/)?(def[^/]*|ns)$").ok());

/// What looks like a [`DEFINER`] and isn't. `default-to` and the like
/// define nothing, and a `defmethod` has no docstring: its string is what
/// it dispatches on. Any macro can be a definer, so words that aren't one
/// are what's listed.
static NOT_DEFINER: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^([^/]*/)?(defmethod|default[^/]*|(defer|deferred|deflate|defeat|defend|defuse)([^a-z/][^/]*)?)$",
    )
    .ok()
});

/// What defines a name but gives it no value, so that a string at the end
/// of the form is a docstring.
const VALUELESS_DEFINERS: &[&str] = &["ns", "defprotocol"];

/// The most prefixes, such as `'` and `#_`, that a form can be inside. The
/// reader calls itself for each, and limits only how deep lists nest.
const MAX_PREFIXES: usize = 256;

/// Where each comment of `source` is, and each docstring, with its quotes,
/// for which the flag is set. In no order.
pub(super) fn comments(source: &str) -> Result<Vec<(Range<usize>, bool)>, String> {
    let mut options = Options::clojure();
    options.shebang_line = true;
    // A discarded form's docstrings are prose, as its comments are.
    options.keep_discarded = true;

    if has_too_many_prefixes(source, &options) {
        return Err(format!(
            "it has a form inside more than {MAX_PREFIXES} prefixes"
        ));
    }
    let mut found: Vec<(Range<usize>, bool)> = lispexp::lex(source, &options)
        .filter(|token| token.kind == TokenKind::LineComment)
        .map(|token| (token.span.into(), false))
        .collect();
    let mut unread = lispexp::parse(source, &options).data;
    while let Some(form) = unread.pop() {
        found.extend(docstring(&form).map(|range| (range, true)));
        unread.extend(parts(form));
    }
    Ok(found)
}

/// Whether a form in `source` is inside more than [`MAX_PREFIXES`].
fn has_too_many_prefixes(source: &str, options: &Options) -> bool {
    // For each list the next token is in, the prefixes that the list is
    // inside, and whether it's metadata, which comes before its form.
    let mut lists: Vec<(usize, bool)> = Vec::new();
    let mut prefixes = 0;
    let mut is_metadata = false;
    lispexp::lex(source, options).any(|token| {
        match token.kind {
            TokenKind::Whitespace | TokenKind::LineComment => return false,
            TokenKind::Prefix(_) | TokenKind::HashTag => prefixes += 1,
            TokenKind::Open(_) | TokenKind::HashOpen(_) => lists.push((prefixes, is_metadata)),
            _ => {
                if matches!(token.kind, TokenKind::Close(_)) {
                    (prefixes, is_metadata) = lists.pop().unwrap_or_default();
                }
                if !is_metadata {
                    prefixes = lists.last().map_or(0, |(outside, _)| *outside);
                }
            }
        }
        is_metadata = token.kind == TokenKind::Prefix(Prefix::Meta);
        prefixes > MAX_PREFIXES
    })
}

/// The forms right inside `form`.
fn parts(form: Datum<'_>) -> Vec<Datum<'_>> {
    match form.kind {
        DatumKind::List { items, .. } => items,
        DatumKind::Prefixed { inner, arg, .. } => {
            arg.into_iter().chain([inner]).map(|form| *form).collect()
        }
        DatumKind::HashLiteral { inner, .. } => inner.into_iter().map(|form| *form).collect(),
        _ => Vec::new(),
    }
}

/// Where the docstring of `form` is, if it defines something: a string
/// after the name, or after the schema of what it returns. When it's the
/// last thing in the form it's the value, if the form has one.
fn docstring(form: &Datum<'_>) -> Option<Range<usize>> {
    let DatumKind::List {
        delim: Delim::Round,
        items,
        ..
    } = &form.kind
    else {
        return None;
    };
    let mut parts = items.iter().filter(|part| !is_discarded(part));
    let definer = parts.next()?.as_symbol().filter(|name| defines(name))?;
    without_metadata(parts.next()?).as_symbol()?;
    let mut doc = parts.next()?;
    if doc.as_keyword().is_some() {
        doc = parts.nth(1)?;
    }
    let name = definer.rsplit_once('/').map_or(definer, |(_, name)| name);
    let is_doc = parts.next().is_some() || VALUELESS_DEFINERS.contains(&name);
    // A regex is a string to the reader.
    let is_string = doc.as_str().is_some_and(|text| text.starts_with('"'));
    (is_string && is_doc).then(|| doc.span.into())
}

fn defines(name: &str) -> bool {
    let matches = |regex: &Option<Regex>| regex.as_ref().is_some_and(|r| r.is_match(name));
    matches(&DEFINER) && !matches(&NOT_DEFINER)
}

/// Whether it's `#_ form`, which Clojure doesn't read.
fn is_discarded(form: &Datum<'_>) -> bool {
    matches!(
        form.kind,
        DatumKind::Prefixed {
            prefix: Prefix::Discard,
            ..
        }
    )
}

/// `name`, for `^:private name`.
fn without_metadata<'a, 'src>(mut form: &'a Datum<'src>) -> &'a Datum<'src> {
    while let DatumKind::Prefixed {
        prefix: Prefix::Meta,
        inner,
        ..
    } = &form.kind
    {
        form = inner;
    }
    form
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn too_many_prefixes_are_not_read() {
        for source in ["'", "#_", "^a ", "^{:a 1} ", "('", "[#_ @", "(^a ", "#a "] {
            let source = source.repeat(5_000);
            assert!(comments(&source).is_err(), "{}", &source[..10]);
        }
    }

    #[test]
    fn prefixes_on_forms_beside_each_other_are_read() {
        for source in [
            "'a ",
            "#_ a ",
            "^a b ",
            "^{:a 1} b ",
            "'(a) ",
            "#a b ",
            "('a) ",
        ] {
            let source = format!("({}) ; One", source.repeat(1_000));
            assert_eq!(comments(&source).map(|found| found.len()), Ok(1));
        }
    }

    #[test]
    fn as_many_prefixes_and_lists_as_are_read_do_not_overflow_the_stack() {
        let source = format!("{}{}", "'".repeat(MAX_PREFIXES), "(".repeat(5_000));
        assert!(comments(&source).is_ok());
    }
}
