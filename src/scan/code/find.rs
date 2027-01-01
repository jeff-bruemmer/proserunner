//! Finds the comments and docstrings in source code, with its language's
//! parser, within a time limit.

use std::collections::HashSet;
use std::ops::Range;
use std::time::{Duration, Instant};

use tree_sitter::{Node, ParseOptions, Parser, Query, QueryCursor, QueryCursorOptions, Tree};

use super::comment::{self, Comment};
use super::{Language, Syntax, TreeSitter};
use crate::scan::clojure;
use crate::scan::decoded::whitespace;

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
pub(super) fn comments(language: Language, source: &str) -> Result<Vec<Comment<'_>>, String> {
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
                comment::docstring(text, range.start, grammar)
            } else {
                comment::comment(text, range.start, grammar)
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
    pub(super) fn query(&self) -> Result<&Query, String> {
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

#[cfg(test)]
mod tests {
    use super::super::PYTHON;
    use super::*;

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
}
