//! A linear regex that says where a backtracking one can't match, so the
//! slow one runs only where it might.

use fancy_regex::{Assertion, Expr};
use regex::Regex;

/// `pattern` without its lookaround. Lookaround only rules matches out,
/// so text this doesn't match holds no match of `pattern` either.
///
/// `None` when `pattern` has something else a linear regex can't say, or
/// repeats without a limit: one that can run out of its backtracking
/// budget has to run, to report that it did.
pub(super) fn relaxed(pattern: &str) -> Option<Regex> {
    let tree = Expr::parse_tree(pattern).ok()?;
    let mut source = String::new();
    without_lookaround(&tree.expr)?.to_str(&mut source, 0);
    Regex::new(&source).ok()
}

fn without_lookaround(expr: &Expr) -> Option<Expr> {
    let all =
        |exprs: &[Expr]| -> Option<Vec<Expr>> { exprs.iter().map(without_lookaround).collect() };
    match expr {
        Expr::LookAround(..) => Some(Expr::Empty),
        Expr::Concat(parts) => all(parts).map(Expr::Concat),
        Expr::Alt(branches) => all(branches).map(Expr::Alt),
        Expr::Group(inner) => without_lookaround(inner).map(|e| Expr::Group(e.into())),
        Expr::Repeat {
            child,
            lo,
            hi,
            greedy,
        } if *hi != usize::MAX => Some(Expr::Repeat {
            child: Box::new(without_lookaround(child)?),
            lo: *lo,
            hi: *hi,
            greedy: *greedy,
        }),
        Expr::Assertion(Assertion::EndTextIgnoreTrailingNewlines { .. }) => None,
        Expr::Empty
        | Expr::Any { .. }
        | Expr::Assertion(_)
        | Expr::Literal { .. }
        | Expr::Delegate { .. } => Some(expr.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookaround_is_dropped() {
        let re = relaxed(r"(?i)\bdoes not have\b(?! to\b)").unwrap();
        assert!(re.is_match("It Does not have one"));
        assert!(re.is_match("does not have to"));
        assert!(!re.is_match("does not haven"));
        let re = relaxed(r"(?<=a )(b|[cd]{2})x?").unwrap();
        assert!(re.is_match("b"));
        assert!(re.is_match("cd"));
        assert!(!re.is_match("c"));
    }

    #[test]
    fn patterns_that_can_run_out_of_budget_always_run() {
        assert!(relaxed(r"(a|aa)+\1b").is_none());
        assert!(relaxed(r"a+(?=b)").is_none());
        assert!(relaxed(r"(a)\1").is_none());
    }
}
