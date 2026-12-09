//! `--ignore-issues` and `--ignore-all`: which issues a check ignores, and
//! adding them to an ignore list.
//!
//! [`select`] chooses, and does no I/O. [`ignore_reported`] prints what it
//! chose, writes the list, and returns what it wrote, so the check can hide
//! those issues the way the next run will.

use std::collections::HashSet;
use std::ops::RangeInclusive;

use proserunner::ctx::{Ctx, ListScope};
use proserunner::ignores::{self, Entry, Ignores};
use proserunner::rules::RuleIndex;
use proserunner::workspace::{Workspace, Writer};
use proserunner::{Error, Result, english};

use super::last_run::Shown;
use super::{console, ignore};
use crate::cli::ScopeArgs;

/// The issues to ignore, and those the numbers name that this run can't.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub chosen: Vec<Shown>,
    /// Issues the numbers name that this run can't ignore, and why.
    pub missing: Vec<(Shown, Missing)>,
    /// Whether the numbers are this run's, since no last run was kept.
    pub numbered_now: bool,
}

/// Why an issue the numbers name isn't ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Missing {
    /// This run doesn't find it: it was fixed since.
    Gone,
    /// `--rule` leaves its rule out of this run, so this run can't tell.
    LeftOutByRule,
}

/// The issues to ignore. `numbers` are `--ignore-issues`', or `None` for
/// `--ignore-all`, which chooses every `current` issue. The numbers are
/// the `last` run's when one was kept, so they name what a person saw,
/// even after the files changed; otherwise, `current`'s. `kept_rules` are
/// the ids `--rule` keeps, if it was given. A number past the end is an
/// error.
pub(crate) fn select(
    numbers: Option<&[RangeInclusive<usize>]>,
    last: Option<Vec<Shown>>,
    current: Vec<Shown>,
    kept_rules: Option<&HashSet<String>>,
) -> Result<Selection> {
    let Some(numbers) = numbers else {
        return Ok(Selection {
            chosen: current,
            missing: Vec::new(),
            numbered_now: false,
        });
    };
    let numbered_now = last.is_none();
    let (numbered, run) = match last {
        Some(last) => (last, "the last run"),
        None => (current.clone(), "this run"),
    };
    in_range(numbers, numbered.len(), run)?;
    let mut chosen = Vec::new();
    let mut missing = Vec::new();
    let picked = numbered
        .into_iter()
        .filter(|s| numbers.iter().any(|r| r.contains(&s.number)));
    for s in picked {
        let written = written(&s);
        if current.iter().any(|c| {
            c.path
                .as_deref()
                .is_some_and(|path| written.hides_issue(&c.rule, &ignores::key(&c.matched), path))
        }) {
            chosen.push(s);
        } else if kept_rules.is_some_and(|kept| !kept.contains(&s.rule)) {
            missing.push((s, Missing::LeftOutByRule));
        } else {
            missing.push((s, Missing::Gone));
        }
    }
    Ok(Selection {
        chosen,
        missing,
        numbered_now,
    })
}

/// The ignore written for `shown`, as a run applies it: filed under the
/// file it names, so `shown` is still there if it hides an issue of this
/// run.
fn written(shown: &Shown) -> Ignores {
    let mut written = Ignores::default();
    if let Some(path) = &shown.path {
        written.insert_at(path.clone(), entry(shown, shown.file.clone()), "");
    }
    written
}

/// The `[[issue]]` written for `s`, naming its file as `file`.
fn entry(s: &Shown, file: String) -> Entry {
    Entry::new(file, Some(s.rule.clone()), s.matched.clone())
}

/// An error unless every number is one of the `total` that `run` found.
fn in_range(numbers: &[RangeInclusive<usize>], total: usize, run: &str) -> Result<()> {
    let past_end = numbers
        .iter()
        .find(|r| *r.end() > total)
        .map(|r| (*r.start()).max(total + 1));
    match past_end {
        None => Ok(()),
        Some(n) => Err(Error::Usage(match total {
            0 => format!("--ignore-issues: {run} found no issues"),
            1 => format!("--ignore-issues: there's no issue {n}; {run} found 1"),
            _ => format!("--ignore-issues: there's no issue {n}; {run} found {total} (1-{total})"),
        })),
    }
}

/// How many issues `--ignore-issues` lists by name.
const LISTED: usize = 20;

/// An issue as `--ignore-issues` names it: `"utilize" in a.md (rule)`.
fn described(s: &Shown) -> String {
    format!("\"{}\" in {} ({})", s.matched, s.file, s.rule)
}

/// `--ignore-issues` and `--ignore-all`: adds the issues [`select`]
/// chooses to the ignore list `scope` names, and returns what it added, as
/// a run would read it. `only` is the rules `--rule` keeps, if it was
/// given.
pub(crate) fn ignore_reported(
    ctx: &Ctx,
    workspace: &Workspace,
    scope: ScopeArgs,
    numbers: Option<&[RangeInclusive<usize>]>,
    last: Option<Vec<Shown>>,
    current: Vec<Shown>,
    only: Option<&HashSet<RuleIndex>>,
) -> Result<Ignores> {
    let kept_rules: Option<HashSet<String>> = only.map(|only| {
        only.iter()
            .filter_map(|&rule| workspace.rules.get(rule))
            .map(|rule| rule.id.clone())
            .collect()
    });
    let Selection {
        chosen,
        missing,
        numbered_now,
    } = select(numbers, last, current, kept_rules.as_ref())?;
    if numbered_now {
        console::status(
            ctx,
            "No earlier run of these paths from here was kept, so the numbers are this run's.",
        );
    }
    for (s, why) in &missing {
        let why = match why {
            Missing::Gone => "isn't there any more",
            Missing::LeftOutByRule => "isn't ignored: --rule leaves its rule out of this run",
        };
        console::status(ctx, &format!("[{}] {} {why}.", s.number, described(s)));
    }
    if chosen.is_empty() {
        console::status(ctx, "No issues to ignore.");
        return Ok(Ignores::default());
    }

    let writer = if numbers.is_some() {
        Writer::Issues
    } else {
        Writer::All
    };
    let scope = workspace.settings.target(scope.choice(), writer)?;
    let entries: Vec<Entry> = chosen
        .iter()
        .filter_map(|s| Some(entry(s, ignores::file_for(ctx, &scope, s.path.as_deref()?))))
        .collect();
    let added = ignores::edit(ctx, &scope, |store| {
        let mut added = 0;
        for entry in entries.iter().cloned() {
            if store.add_issue(entry) {
                added += 1;
            }
        }
        Ok(added)
    })?;
    let path = ignores::path(ctx, &scope)?;
    let list = format!("{} ({})", ignore::list_name(&scope), ctx.display(&path));
    let ignored = english::count(chosen.len(), "issue");
    if numbers.is_some() {
        console::status(
            ctx,
            &format!("Ignored {ignored} in {list}, each wherever its match is in its file:"),
        );
        for s in chosen.iter().take(LISTED) {
            console::status(ctx, &format!("  [{}] {}", s.number, described(s)));
        }
        if chosen.len() > LISTED {
            console::status(
                ctx,
                &format!("  and {} more.", english::number(chosen.len() - LISTED)),
            );
        }
    } else {
        console::status(ctx, &format!("Ignored {ignored} in {list}."));
    }
    if added < chosen.len() {
        console::status(
            ctx,
            &format!(
                "{} already had an ignore.",
                english::count(chosen.len() - added, "issue")
            ),
        );
    }
    Ok(as_read(ctx, &scope, &ctx.display(&path), entries))
}

/// `entries` of the list at `scope`, as a run that reads it has them.
fn as_read(ctx: &Ctx, scope: &ListScope, origin: &str, entries: Vec<Entry>) -> Ignores {
    let mut read = Ignores::default();
    read.insert(ctx, scope, origin, entries);
    read
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn shown(number: usize, rule: &str, matched: &str) -> Shown {
        Shown {
            number,
            path: Some(PathBuf::from("/w/a.md")),
            file: "a.md".into(),
            rule: format!("default/{rule}"),
            matched: matched.into(),
        }
    }

    fn issues() -> Vec<Shown> {
        vec![
            shown(1, "needless-variants", "utilize"),
            shown(2, "corporate-speak", "synergy"),
            shown(3, "jargon", "per your request"),
        ]
    }

    /// `--ignore-issues`' numbers, as a person types them.
    fn numbers(typed: &str) -> Vec<RangeInclusive<usize>> {
        ignores::parse_numbers(typed).unwrap()
    }

    fn usage(e: Error) -> String {
        match e {
            Error::Usage(m) => m,
            e => panic!("not a usage error: {e}"),
        }
    }

    #[test]
    fn a_number_past_the_end_says_how_many_there_are() {
        let past = |total: usize| {
            let current: Vec<Shown> = issues().into_iter().take(total).collect();
            usage(select(Some(&numbers("2-4")), None, current, None).unwrap_err())
        };
        assert_eq!(past(0), "--ignore-issues: this run found no issues");
        assert_eq!(
            past(1),
            "--ignore-issues: there's no issue 2; this run found 1"
        );
        assert_eq!(
            past(3),
            "--ignore-issues: there's no issue 4; this run found 3 (1-3)"
        );
        let last = usage(select(Some(&numbers("9")), Some(issues()), issues(), None).unwrap_err());
        assert_eq!(
            last,
            "--ignore-issues: there's no issue 9; the last run found 3 (1-3)"
        );
    }

    #[test]
    fn an_issue_fixed_since_the_last_run_is_gone() {
        // "utilize" was fixed, so this run numbers the others from 1.
        let current = vec![
            shown(1, "corporate-speak", "Synergy"),
            shown(2, "jargon", "per your request"),
        ];
        let selection = select(Some(&numbers("1-2")), Some(issues()), current, None).unwrap();
        assert_eq!(selection.chosen, [shown(2, "corporate-speak", "synergy")]);
        assert_eq!(
            selection.missing,
            [(shown(1, "needless-variants", "utilize"), Missing::Gone)]
        );
        assert!(!selection.numbered_now);
    }

    #[test]
    fn an_issue_of_a_rule_left_out_by_rule_says_so() {
        let current = vec![shown(1, "needless-variants", "utilize")];
        let kept: HashSet<String> = ["default/needless-variants".to_owned()].into();
        let selection =
            select(Some(&numbers("1-2")), Some(issues()), current, Some(&kept)).unwrap();
        assert_eq!(selection.chosen, [shown(1, "needless-variants", "utilize")]);
        assert_eq!(
            selection.missing,
            [(
                shown(2, "corporate-speak", "synergy"),
                Missing::LeftOutByRule
            )]
        );
    }

    #[test]
    fn with_no_last_run_the_numbers_are_this_runs() {
        let selection = select(Some(&numbers("2")), None, issues(), None).unwrap();
        assert!(selection.numbered_now);
        assert_eq!(selection.chosen, [shown(2, "corporate-speak", "synergy")]);
        assert!(selection.missing.is_empty());
    }

    #[test]
    fn ignore_all_chooses_every_current_issue() {
        let selection = select(None, Some(Vec::new()), issues(), None).unwrap();
        assert_eq!(
            selection,
            Selection {
                chosen: issues(),
                missing: Vec::new(),
                numbered_now: false,
            }
        );
    }

    #[test]
    fn a_newly_written_entry_hides_the_issue_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(
            dir.path().join("work"),
            Some(dir.path().join("home")),
            None,
            true,
        );
        let scope = ListScope::Global;
        let e = Entry::new(
            "~/a.md".into(),
            Some("default/jargon".into()),
            "Due  To".into(),
        );
        let read = as_read(&ctx, &scope, "ignores.toml", vec![e]);
        let file = dir.path().join("home/a.md");
        assert!(read.hides_issue("default/jargon", &ignores::key("due to"), &file));
        assert!(!read.hides_issue(
            "default/jargon",
            &ignores::key("due to"),
            &dir.path().join("work/a.md")
        ));
    }

    #[test]
    fn an_issue_in_another_file_is_not_the_same() {
        let mut elsewhere = shown(1, "needless-variants", "utilize");
        elsewhere.path = Some(PathBuf::from("/w/b.md"));
        let selection = select(Some(&numbers("1")), Some(issues()), vec![elsewhere], None).unwrap();
        assert!(selection.chosen.is_empty());
        assert_eq!(selection.missing[0].1, Missing::Gone);
    }
}
