//! `--ignore-issues` and `--ignore-all`: ignoring what a run found.
//!
//! A [`Run`] knows which run of the same paths came before it. Its
//! [`ignore`](Run::ignore) chooses issues by the numbers that run showed,
//! writes them to an ignore list, and checks their files again, so the
//! report hides what the next run's will. [`remember`](Run::remember)
//! keeps this run's numbers for the next, and takes the `Run`, since the
//! last run's are gone after it.
//!
//! [`select`] chooses, and does no I/O.

use std::collections::HashSet;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use proserunner::check::{Checker, RunSettings};
use proserunner::ctx::Ctx;
use proserunner::ignores::{self, Entry, Ignores};
use proserunner::report::{Document, Report, Unchecked};
use proserunner::workspace::{Workspace, Writer};
use proserunner::{Error, Result, english};

use super::last_run::{self, Shown};
use super::{console, ignore};
use crate::cli::{CheckArgs, ScopeArgs};

/// What `--ignore-issues` or `--ignore-all` asks for.
pub(crate) struct Request {
    /// `--ignore-issues`' numbers, or `None` for `--ignore-all`.
    numbers: Option<Vec<RangeInclusive<usize>>>,
    scope: ScopeArgs,
}

impl Request {
    /// What the flags ask for, or `None` when neither is there.
    /// `reads_stdin` is whether the run checks standard input.
    pub(crate) fn from_args(args: &CheckArgs, reads_stdin: bool) -> Result<Option<Request>> {
        if !args.ignore_all && args.ignore_issues.is_none() {
            if args.scope.given() {
                return Err(Error::Usage(
                    "--global and --project choose where --ignore-issues and --ignore-all write"
                        .into(),
                ));
            }
            return Ok(None);
        }
        if reads_stdin && args.stdin_filename.is_none() {
            return Err(Error::Usage(
                "--ignore-issues and --ignore-all need files: issues in standard input have no file to belong to unless --stdin-filename names one"
                    .into(),
            ));
        }
        let numbers = args
            .ignore_issues
            .as_deref()
            .map(ignores::parse_numbers)
            .transpose()
            .map_err(|m| Error::Usage(format!("--ignore-issues: {m}")))?;
        Ok(Some(Request {
            numbers,
            scope: args.scope,
        }))
    }
}

/// A run of `check`: what it checks with, and which paths.
pub(crate) struct Run<'run> {
    pub ctx: &'run Ctx,
    pub workspace: &'run Workspace,
    pub settings: &'run RunSettings,
    pub key: last_run::Key,
}

impl Run<'_> {
    /// Ignores the issues of `documents` that `request` names, and returns
    /// the documents as the next run will see them. `unchecked` are the
    /// inputs this run has no documents for.
    pub(crate) fn ignore(
        &self,
        request: &Request,
        documents: Vec<Document>,
        unchecked: &[Unchecked],
    ) -> Result<Vec<Document>> {
        let ignored_in = self.write(request, &documents, unchecked)?;
        if ignored_in.is_empty() {
            return Ok(documents);
        }
        let policy = self.workspace.reread_policy(self.ctx)?;
        let checker = Checker::new(&self.workspace.rules, &policy, self.settings);
        documents
            .into_iter()
            .map(|document| match &document.source.path {
                // It has its text still: only a document without issues
                // forgets it, and one of those has none to hide.
                Some(path) if ignored_in.contains(path) => {
                    Ok(checker.check(document.source)?.document)
                }
                _ => Ok(document),
            })
            .collect()
    }

    /// Adds the issues of `documents` that [`select`] chooses to the ignore
    /// list the request names, says so, and returns the files they're in.
    fn write(
        &self,
        request: &Request,
        documents: &[Document],
        unchecked: &[Unchecked],
    ) -> Result<HashSet<PathBuf>> {
        let Run {
            ctx,
            workspace,
            settings,
            ref key,
        } = *self;
        let Request { numbers, scope } = request;
        let last = numbers.as_ref().and_then(|_| last_run::load(ctx, key));
        let current = last_run::shown(&workspace.rules, documents);
        let kept_rules: Option<HashSet<String>> = settings.keep.only.as_ref().map(|only| {
            only.iter()
                .filter_map(|&rule| workspace.rules.get(rule))
                .map(|rule| rule.id.clone())
                .collect()
        });
        let unchecked: HashSet<&Path> =
            unchecked.iter().filter_map(|u| u.path.as_deref()).collect();
        let Selection {
            chosen,
            missing,
            numbered_now,
        } = select(
            numbers.as_deref(),
            last,
            current,
            kept_rules.as_ref(),
            &unchecked,
        )?;
        if numbered_now {
            console::status(
                ctx,
                "No earlier run of these paths from here was kept, so the numbers are this run's.",
            );
        }
        for (s, why) in &missing {
            let why = match why {
                Missing::Gone => "isn't there any more",
                Missing::Unchecked => "isn't ignored: its file wasn't checked",
                Missing::LeftOutByRule => "isn't ignored: --rule leaves its rule out of this run",
            };
            console::status(ctx, &format!("[{}] {} {why}.", s.number, described(s)));
        }
        if chosen.is_empty() {
            console::status(ctx, "No issues to ignore.");
            return Ok(HashSet::new());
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
        let added = ignores::edit(ctx, &scope, |store| store.add_issues(entries))?;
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
        Ok(chosen.into_iter().filter_map(|s| s.path).collect())
    }

    /// Keeps the numbers `report` shows, for the next run of these paths.
    pub(crate) fn remember(self, report: &Report<'_>) {
        last_run::save(self.ctx, &self.key, report);
    }
}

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
    /// Its file wasn't checked, so this run can't tell.
    Unchecked,
    /// `--rule` leaves its rule out of this run, so this run can't tell.
    LeftOutByRule,
}

/// The issues to ignore. `numbers` are `--ignore-issues`', or `None` for
/// `--ignore-all`, which chooses every `current` issue. The numbers are
/// the `last` run's when one was kept, so they name what a person saw,
/// even after the files changed; otherwise, `current`'s. `kept_rules` are
/// the ids `--rule` keeps, if it was given, and `unchecked` the files the
/// run couldn't check. A number past the end is an error.
pub(crate) fn select(
    numbers: Option<&[RangeInclusive<usize>]>,
    last: Option<Vec<Shown>>,
    current: Vec<Shown>,
    kept_rules: Option<&HashSet<String>>,
    unchecked: &HashSet<&Path>,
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
        } else if s.path.as_deref().is_some_and(|p| unchecked.contains(p)) {
            missing.push((s, Missing::Unchecked));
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

#[cfg(test)]
mod tests {
    use std::fs;

    use proserunner::report;
    use proserunner::scan::Format;
    use proserunner::source::Source;
    use proserunner::workspace::UseIgnores;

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
            usage(select(Some(&numbers("2-4")), None, current, None, &HashSet::new()).unwrap_err())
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
        let last = usage(
            select(
                Some(&numbers("9")),
                Some(issues()),
                issues(),
                None,
                &HashSet::new(),
            )
            .unwrap_err(),
        );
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
        let selection = select(
            Some(&numbers("1-2")),
            Some(issues()),
            current,
            None,
            &HashSet::new(),
        )
        .unwrap();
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
        let selection = select(
            Some(&numbers("1-2")),
            Some(issues()),
            current,
            Some(&kept),
            &HashSet::new(),
        )
        .unwrap();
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
        let selection = select(Some(&numbers("2")), None, issues(), None, &HashSet::new()).unwrap();
        assert!(selection.numbered_now);
        assert_eq!(selection.chosen, [shown(2, "corporate-speak", "synergy")]);
        assert!(selection.missing.is_empty());
    }

    #[test]
    fn ignore_all_chooses_every_current_issue() {
        let selection = select(None, Some(Vec::new()), issues(), None, &HashSet::new()).unwrap();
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
    fn an_issue_in_another_file_is_not_the_same() {
        let mut elsewhere = shown(1, "needless-variants", "utilize");
        elsewhere.path = Some(PathBuf::from("/w/b.md"));
        let selection = select(
            Some(&numbers("1")),
            Some(issues()),
            vec![elsewhere],
            None,
            &HashSet::new(),
        )
        .unwrap();
        assert!(selection.chosen.is_empty());
        assert_eq!(selection.missing[0].1, Missing::Gone);
    }

    /// Checks `name` in the project `ctx` is in, as `check` does, ignores
    /// what `ignore` says to, and returns the matches left to report.
    fn run(ctx: &Ctx, name: &str, ignore: Option<Request>) -> Vec<String> {
        let workspace = Workspace::load(ctx, ctx.project(), None, UseIgnores::Yes).unwrap();
        let settings = RunSettings::try_new(&workspace.settings.config).unwrap();
        let path = ctx.absolute(Path::new(name));
        let text = fs::read_to_string(&path).unwrap();
        let source = Source::new(name, Some(path.clone()), Format::Markdown, text);
        let checked = Checker::new(&workspace.rules, &workspace.policy, &settings)
            .check(source)
            .unwrap();
        let run = Run {
            ctx,
            workspace: &workspace,
            settings: &settings,
            key: last_run::Key::new(ctx, &[path], None),
        };
        let mut documents = vec![checked.document];
        if let Some(request) = &ignore {
            documents = run.ignore(request, documents, &[]).unwrap();
        }
        let report = report::build(&workspace.rules, &documents);
        run.remember(&report);
        report.issues.iter().map(|i| i.matched.to_owned()).collect()
    }

    /// `--ignore-issues` with these numbers, or `--ignore-all`.
    fn request(typed: Option<&str>) -> Option<Request> {
        Some(Request {
            numbers: typed.map(numbers),
            scope: ScopeArgs {
                global: false,
                project: false,
            },
        })
    }

    #[test]
    fn a_run_ignores_what_the_last_one_numbered_and_reports_as_the_next_will() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        fs::create_dir_all(root.join(".proserunner")).unwrap();
        let ctx = Ctx::new(root.clone(), Some(dir.path().join("home")), None, true);
        let write = |text: &str| fs::write(root.join("a.md"), text).unwrap();

        write("We utilize synergy, per your request.\n");
        let first = run(&ctx, "a.md", None);
        assert_eq!(first, ["utilize", "synergy", "per your request"]);

        // Fixing the first moves the others up, but 2 still means what the
        // last run showed.
        write("We use synergy, per your request.\n");
        let left = run(&ctx, "a.md", request(Some("2")));
        assert_eq!(left, ["per your request"]);
        assert_eq!(run(&ctx, "a.md", None), left);

        assert!(run(&ctx, "a.md", request(None)).is_empty());
        assert!(run(&ctx, "a.md", None).is_empty());
    }
}
