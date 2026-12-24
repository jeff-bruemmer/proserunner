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
    let mut tree = Expr::parse_tree(pattern).ok()?;
    if !drop_lookaround(&mut tree.expr) {
        return None;
    }
    let mut source = String::new();
    tree.expr.to_str(&mut source, 0);
    Regex::new(&source).ok()
}

/// Empties each lookaround in `expr`. False when what's left isn't for a
/// linear regex: see [`relaxed`].
fn drop_lookaround(expr: &mut Expr) -> bool {
    match expr {
        Expr::LookAround(..) => {
            *expr = Expr::Empty;
            true
        }
        Expr::Repeat { hi: usize::MAX, .. }
        | Expr::Assertion(Assertion::EndTextIgnoreTrailingNewlines { .. }) => false,
        Expr::Concat(_) | Expr::Alt(_) | Expr::Group(_) | Expr::Repeat { .. } => {
            expr.children_iter_mut().all(drop_lookaround)
        }
        Expr::Empty
        | Expr::Any { .. }
        | Expr::Assertion(_)
        | Expr::Literal { .. }
        | Expr::Delegate { .. } => true,
        _ => false,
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
