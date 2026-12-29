//! What to write in place of an issue's match: its suggestions, as they
//! read in the source. Pure.

use crate::lint::Issue;
use crate::prose;
use crate::rules::{EntryKind, RuleSet};

/// What can replace `issue.span` in `source`: each of the issue's
/// suggestions, best first, in the case of the match. A term keeps its own
/// case, as does a suggestion that changes only case. None when there are no
/// suggestions, or when the match holds markup (`very* unique`) or a
/// comment's markers, which a replacement would take out.
#[must_use]
pub fn replacements(rules: &RuleSet, source: &str, issue: &Issue) -> Vec<String> {
    let Some(rule) = rules.get(issue.rule) else {
        return Vec::new();
    };
    let Some(wording) = rule.wording(issue.entry) else {
        return Vec::new();
    };
    let original = source.get(issue.span.clone()).unwrap_or_default();
    if prose::normalize(original) != issue.matched {
        return Vec::new();
    }
    let is_term = rule
        .entry(issue.entry)
        .is_some_and(|e| e.kind == EntryKind::Term);
    wording
        .suggestions(&issue.matched, &rule.name, &issue.args)
        .into_iter()
        .map(|suggestion| {
            let as_written = is_term || suggestion.to_lowercase() == issue.matched.to_lowercase();
            if as_written {
                suggestion
            } else {
                preserve_case(&issue.matched, &suggestion)
            }
        })
        .collect()
}

/// `Utilize` → `Use`, `UTILIZE` → `USE`, `utilize` → `use`.
fn preserve_case(matched: &str, replacement: &str) -> String {
    let letters: Vec<char> = matched.chars().filter(|c| c.is_alphabetic()).collect();
    let all_upper = letters.len() > 1 && letters.iter().all(|c| c.is_uppercase());
    if all_upper {
        return replacement.to_uppercase();
    }
    let starts_upper = matched.chars().next().is_some_and(char::is_uppercase);
    let mut chars = replacement.chars();
    match chars.next() {
        Some(first) if starts_upper && first.is_lowercase() => {
            first.to_uppercase().chain(chars).collect()
        }
        _ => replacement.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lint;
    use crate::rules;
    use crate::scan::{Format, Options};

    #[test]
    fn case_is_preserved() {
        assert_eq!(preserve_case("Utilize", "use"), "Use");
        assert_eq!(preserve_case("UTILIZE", "use"), "USE");
        assert_eq!(preserve_case("utilize", "use"), "use");
        assert_eq!(preserve_case("In order to", "to"), "To");
        assert_eq!(preserve_case("a", "GitHub"), "GitHub");
    }

    #[test]
    fn one_for_each_suggestion_and_none_through_markup() {
        let rules = RuleSet::compile(rules::builtin()).rules;
        let found = |source: &str| -> Vec<String> {
            lint::document(&rules, Format::Markdown, source, Options::default())
                .issues
                .iter()
                .flat_map(|issue| replacements(&rules, source, issue))
                .collect()
        };
        assert_eq!(
            found("Due to the fact that it rained.\n"),
            ["Because", "Since", "Why"]
        );
        assert!(found("*Due to* the fact that it rained.\n").is_empty());
    }
}
