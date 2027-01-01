//! Where a Clojure file's comments and docstrings are, through `lispexp`.

use std::ops::Range;

use lispexp::{Datum, DatumKind, Delim, Options, Prefix, TokenKind};

/// Words that start as a definer does and aren't one, alone or before more
/// words, as in `defer-all`. Any macro can be a definer, so words that
/// aren't one are what's listed.
const NOT_DEFINERS: &[&str] = &["defer", "deferred", "deflate", "defeat", "defend", "defuse"];

/// What defines a name but gives it no value, so that a string at the end
/// of the form is a docstring.
const VALUELESS_DEFINERS: &[&str] = &["ns", PROTOCOL];

/// What defines methods, each of which can end with a docstring.
const PROTOCOL: &str = "defprotocol";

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
        let docstrings = docstring(&form).into_iter().chain(method_docstrings(&form));
        found.extend(docstrings.map(|range| (range, true)));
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
    let mut parts = read_parts(form);
    let definer = parts.next()?.as_symbol().filter(|name| defines(name))?;
    without_metadata(parts.next()?).as_symbol()?;
    let mut doc = parts.next()?;
    if doc.as_keyword().is_some() {
        doc = parts.nth(1)?;
    }
    let is_doc = parts.next().is_some() || VALUELESS_DEFINERS.contains(&unqualified(definer));
    string(doc).filter(|_| is_doc)
}

/// Where the docstrings of the methods of `form` are, if it's a protocol.
fn method_docstrings(form: &Datum<'_>) -> Vec<Range<usize>> {
    let mut parts = read_parts(form);
    let is_protocol = parts
        .next()
        .and_then(Datum::as_symbol)
        .is_some_and(|name| unqualified(name) == PROTOCOL);
    if !is_protocol {
        return Vec::new();
    }
    parts.filter_map(method_docstring).collect()
}

/// Where the docstring of a protocol's `method` is: `(name [this] "…")`.
fn method_docstring(method: &Datum<'_>) -> Option<Range<usize>> {
    let mut parts = read_parts(method);
    without_metadata(parts.next()?).as_symbol()?;
    string(parts.last()?)
}

/// Where `form` is, if it's a string. A regex is one to the reader.
fn string(form: &Datum<'_>) -> Option<Range<usize>> {
    form.as_str()
        .filter(|text| text.starts_with('"'))
        .map(|_| form.span.into())
}

/// `name` without its namespace.
fn unqualified(name: &str) -> &str {
    name.rsplit_once('/').map_or(name, |(_, name)| name)
}

/// What Clojure reads in `form`, if it's a list in parentheses. In
/// `#_ #_ a b`, the first `#_` discards `b`, which is beside it here.
fn read_parts<'a, 'src>(form: &'a Datum<'src>) -> impl Iterator<Item = &'a Datum<'src>> {
    let items = match &form.kind {
        DatumKind::List {
            delim: Delim::Round,
            items,
            ..
        } => items.as_slice(),
        _ => &[],
    };
    // How many forms are still to be discarded.
    let mut owed = 0_usize;
    items.iter().filter(move |item| {
        let discards = discards(item);
        let is_read = discards == 0 && owed == 0;
        owed = (owed + discards).saturating_sub(1);
        is_read
    })
}

/// Whether `name` defines a name. Only what's after the namespace counts:
/// `deferred/chain` defines nothing. Nor do `default-to` and the like, and a
/// `defmethod` has no docstring: its string is what it dispatches on.
fn defines(name: &str) -> bool {
    let name = unqualified(name);
    let starts_with_word = |word: &&str| {
        name.strip_prefix(word)
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_lowercase()))
    };
    let is_other = name == "defmethod"
        || name.starts_with("default")
        || NOT_DEFINERS.iter().any(starts_with_word);
    name == "ns" || (name.starts_with("def") && !is_other)
}

/// How many `#_` are right before `form`. Clojure doesn't read it if any are.
fn discards(mut form: &Datum<'_>) -> usize {
    let mut count = 0;
    while let DatumKind::Prefixed {
        prefix: Prefix::Discard,
        inner,
        ..
    } = &form.kind
    {
        form = inner;
        count += 1;
    }
    count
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
