//! `check`: walk, read, lint, apply policy, report. Also
//! `--ignore-issues` and `--ignore-all`, which ignore what a check finds.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use proserunner::check::{Checked, Checker, RunSettings, Warning};
use proserunner::config;
use proserunner::ctx::Ctx;
use proserunner::format::Output;
use proserunner::ignores::{self, Ignores};
use proserunner::report::{self, Report};
use proserunner::rules::{Level, RuleIndex, RuleSet};
use proserunner::scan::Format;
use proserunner::walk::{self, Filters, FormatOf, Input};
use proserunner::workspace::{UseIgnores, Workspace};
use proserunner::{Error, Result};
use proserunner::{english, format};

use super::last_run;
use super::setup;
use super::{EXIT_ERROR, EXIT_ISSUES, EXIT_OK, console, ignore_by_number};
use crate::cli::{self, CheckArgs};

const STDIN_NAME: &str = "<stdin>";

pub(crate) fn check(ctx: &Ctx, args: &CheckArgs, config_file: Option<&Path>) -> Result<u8> {
    use rayon::iter::{IntoParallelRefIterator as _, ParallelIterator as _};
    use std::io::IsTerminal as _;

    let start = Instant::now();
    let paths = paths(args)?;
    let ignoring = args.ignore_all || args.ignore_issues.is_some();
    if args.scope.given() && !ignoring {
        return Err(Error::Usage(
            "--global and --project choose where --ignore-issues and --ignore-all write".into(),
        ));
    }
    let reads_stdin = paths.iter().any(|p| p.as_os_str() == walk::STDIN);
    if ignoring && reads_stdin && args.stdin_filename.is_none() {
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

    let checked = paths
        .iter()
        .chain(&args.stdin_filename)
        .map(PathBuf::as_path);
    let ignores = if args.no_ignores {
        UseIgnores::No
    } else {
        UseIgnores::Yes
    };
    let mut workspace = setup::workspace(ctx, ctx.project_for(checked)?, config_file, ignores)?;
    let output = args
        .output
        .unwrap_or(workspace.settings.config.output.value);
    if args.show_suppressed && !SHOWS_SUPPRESSED.contains(&output) {
        return Err(Error::Usage(format!(
            "--show-suppressed works with -o group, plain and json, not -o {output}"
        )));
    }
    workspace.policy.set_keep_suppressed(args.show_suppressed);
    let only = only_rules(&workspace.rules, &args.rules)?;
    let config = &workspace.settings.config;
    let mut settings = RunSettings::try_new(config)?;
    settings.quoted_text = cli::switch(args.quoted_text, args.no_quoted_text, settings.quoted_text);
    settings.code_blocks = cli::switch(args.code_blocks, args.no_code_blocks, settings.code_blocks);
    settings.only = only;
    workspace.policy.set_only(settings.only.clone());

    let excluded = |p: &Path| config.exclude.is_match(&ctx.absolute(p));
    let format_of = |p: &Path| config.format_of(&ctx.absolute(p));
    let stdin = stdin_as(ctx, args, &format_of)?;
    let mut filters = Filters::new(&ctx.cwd, &format_of);
    filters.exclude = &args.exclude;
    filters.excluded = &excluded;
    filters.force = args.force_exclude;
    filters.stdin_name = args.stdin_filename.as_deref();
    let walk = walk::inputs(&paths, filters)?;
    for skipped in &walk.skipped {
        console::warn(skipped);
    }
    if walk.inputs.contains(&Input::Stdin) && io::stdin().is_terminal() && !ctx.quiet {
        eprintln!("Reading from standard input; press Ctrl-D to finish.");
    }

    let lint = Lint {
        ctx,
        checker: Checker::new(&workspace.rules, &workspace.policy, &settings),
        stdin: &stdin,
        named: &walk.named,
    };
    let read: Vec<Read> = walk
        .inputs
        .par_iter()
        .map(|input| lint.read(input))
        .collect::<Result<_>>()?;
    let mut documents = Vec::with_capacity(read.len());
    let mut formats = Vec::with_capacity(read.len());
    for r in read {
        match r {
            Read::Linted(checked, format) => {
                for w in &checked.warnings {
                    console::warn(&warning_text(w));
                }
                documents.push(checked.document);
                formats.push(format);
            }
            Read::Skipped(why) => console::warn(&why),
        }
    }
    let key = last_run::Key::new(ctx, &paths, args.stdin_filename.as_deref());

    if ignoring {
        let last = numbers.as_ref().and_then(|_| last_run::load(ctx, &key));
        let just_ignored = ignore_by_number::ignore_reported(
            ctx,
            &workspace,
            args.scope,
            numbers.as_deref(),
            last,
            last_run::shown(&workspace.rules, &documents),
            settings.only.as_ref(),
        )?;
        // Check again with the ignores this run wrote, so one pass of the
        // policy hides them as the next run will.
        for (document, format) in documents.iter_mut().zip(&formats) {
            let affected = !just_ignored.accept.is_empty()
                || document
                    .path
                    .as_ref()
                    .is_some_and(|p| just_ignored.issues.contains_key(p));
            if !affected {
                continue;
            }
            let checked = lint.checker.check(
                document.display.clone(),
                document.path.clone(),
                *format,
                document.source.clone(),
                &just_ignored,
            )?;
            *document = checked.document;
        }
    }

    let report = report::build(&workspace.rules, &documents);
    last_run::save(ctx, &key, last_run::shown(&workspace.rules, &documents));
    if output.has_styles() && console::wants_styles() {
        console::styled_stdout(|out| format::write_styled(out, &report, output, &ctx.cwd))?;
    } else {
        console::stdout(|out| format::write(out, &report, output, &ctx.cwd))?;
    }
    if output.has_summary() {
        for line in summary(&report) {
            console::status(ctx, &line);
        }
    }
    if args.timer {
        console::status(
            ctx,
            &format!("Completed in {} ms.", start.elapsed().as_millis()),
        );
    }

    if broken_rules(&workspace) {
        return Ok(EXIT_ERROR);
    }
    let fail_on = args.fail_on.unwrap_or(config.fail_on.value);
    let fails = report.issues.iter().any(|i| i.level >= fail_on);
    Ok(if fails { EXIT_ISSUES } else { EXIT_OK })
}

/// The output formats that show hidden issues.
const SHOWS_SUPPRESSED: [Output; 3] = [Output::Group, Output::Plain, Output::Json];

/// `w` as one line, saying where its pattern gave up and how many other
/// blocks it did too.
fn warning_text(w: &Warning) -> String {
    let others = match w.others {
        0 => String::new(),
        n => format!(" and {}", english::count(n, "other block")),
    };
    format!(
        "{}:{}:{}: `{}` gave up on the pattern `{}` in this block{others} (too much backtracking), so it may have missed issues there",
        w.display, w.position.line, w.position.column, w.rule, w.pattern
    )
}

/// The rules whose issues `--rule` keeps, or `None` to keep every rule's.
/// Each is an id, a name only one rule has, or `source/*`.
fn only_rules(rules: &RuleSet, queries: &[String]) -> Result<Option<HashSet<RuleIndex>>> {
    if queries.is_empty() {
        return Ok(None);
    }
    let mut only = HashSet::new();
    for query in queries {
        let chosen = match config::pattern_source(query) {
            Some(source) => rules.find_source(source),
            None => rules.find(query).map(|rule| vec![rule]),
        };
        let chosen = chosen.map_err(|m| Error::Usage(format!("--rule: {m}")))?;
        only.extend(chosen.into_iter().map(|rule| rule.index));
    }
    Ok(Some(only))
}

/// Whether rule files didn't load, which makes the run an error, saying
/// so when they didn't.
fn broken_rules(workspace: &Workspace) -> bool {
    if workspace.broken_rules > 0 {
        console::warn(&format!(
            "{} didn't load (see above)",
            english::count(workspace.broken_rules, "rule file")
        ));
    }
    workspace.broken_rules > 0
}

/// From this many issues, the summary names the rules and files that
/// found the most, so a first run on a large project shows where to
/// start: a rule to tune, or a file that isn't prose.
const BUSIEST_FROM: usize = 20;

/// How many rules, and files, it names.
const BUSIEST: usize = 5;

/// What goes to standard error after the report: how many files and
/// issues, by level, and in a long report, the rules and files that found
/// the most.
fn summary(report: &Report<'_>) -> Vec<String> {
    let levels: Vec<String> = [Level::Error, Level::Warning, Level::Hint]
        .into_iter()
        .filter_map(|level| {
            let n = report.issues.iter().filter(|i| i.level == level).count();
            (n > 0).then(|| english::count(n, level.as_str()))
        })
        .collect();
    let mut lines = vec![english::summary(
        report.files.len(),
        report.issues.len(),
        &levels,
    )];
    let hidden = report.suppressed.len();
    if hidden > 0 {
        let are = if hidden == 1 { "is" } else { "are" };
        lines.push(format!(
            "{} that config, ignore lists or inline control hide {are} shown last.",
            english::count(hidden, "issue")
        ));
    }
    if report.issues.len() < BUSIEST_FROM {
        return lines;
    }
    let rules = busiest(report.issues.iter().map(|i| i.rule.id.as_str()));
    let files = busiest(report.issues.iter().map(|i| i.file));
    // Counts line up across both lists.
    let width = rules
        .iter()
        .chain(&files)
        .map(|&(_, n)| english::number(n).len())
        .max()
        .unwrap_or(0);
    let counted = |(name, n): (&str, usize)| format!("  {:>width$}  {name}", english::number(n));
    lines.push("The rules that found the most:".into());
    lines.extend(rules.into_iter().map(counted));
    // One file holding them all says nothing a reader doesn't know.
    let several_files = files.len() > 1;
    if several_files {
        lines.push("The files with the most:".into());
        lines.extend(files.into_iter().map(counted));
    }
    lines.push(
        "'proserunner explain RULE' shows what a rule matches and how to turn it off.".into(),
    );
    if several_files {
        lines.push(
            "A file that isn't prose can go in .proserunnerignore, or in check.exclude in config."
                .into(),
        );
    }
    lines
}

/// The [`BUSIEST`] names by how many issues each has, most first, and in
/// name order on a tie.
fn busiest<'report>(names: impl Iterator<Item = &'report str>) -> Vec<(&'report str, usize)> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for name in names {
        *counts.entry(name).or_default() += 1;
    }
    let mut counts: Vec<(&str, usize)> = counts.into_iter().collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    counts.truncate(BUSIEST);
    counts
}

/// The paths to check: as given, or `-` when only `--stdin-format` or
/// `--stdin-filename` says what to read.
fn paths(args: &CheckArgs) -> Result<Vec<PathBuf>> {
    let stdin_flag = match (&args.stdin_filename, args.stdin_format) {
        (Some(_), _) => Some("--stdin-filename"),
        (None, Some(_)) => Some("--stdin-format"),
        (None, None) => None,
    };
    let reads_stdin = args.paths.iter().any(|p| p.as_os_str() == walk::STDIN);
    match stdin_flag {
        Some(_) if args.paths.is_empty() => Ok(vec![PathBuf::from(walk::STDIN)]),
        Some(flag) if !reads_stdin => Err(Error::Usage(format!(
            "{flag} is for standard input; add - to the paths to check it with them"
        ))),
        _ if args.paths.is_empty() => Err(Error::Usage(
            "nothing to check: give a file, a directory, or - for standard input".into(),
        )),
        _ => Ok(args.paths.clone()),
    }
}

/// How standard input is checked and shown.
struct Stdin {
    display: String,
    /// `--stdin-filename`, absolute, so config and ignores apply.
    path: Option<PathBuf>,
    format: Format,
}

/// Standard input as `--stdin-filename` and `--stdin-format` say: the
/// format given, else the file name's, else Markdown.
fn stdin_as(ctx: &Ctx, args: &CheckArgs, format_of: FormatOf<'_>) -> Result<Stdin> {
    let Some(name) = &args.stdin_filename else {
        return Ok(Stdin {
            display: STDIN_NAME.into(),
            path: None,
            format: args.stdin_format.unwrap_or(Format::Markdown),
        });
    };
    let format = args
        .stdin_format
        .or_else(|| format_of(name))
        .ok_or_else(|| {
            Error::Usage(format!(
                "--stdin-filename: {}; --stdin-format chooses one",
                Error::Unsupported(name.clone())
            ))
        })?;
    Ok(Stdin {
        display: ctx.display(name),
        path: Some(ctx.absolute(name)),
        format,
    })
}

/// A file read and checked, or skipped with the reason.
enum Read {
    Linted(Checked, Format),
    Skipped(String),
}

/// A file's text. One that isn't UTF-8 is an error when it was named, and
/// skipped when it was found in a directory, like one that's too large.
fn read_text(path: &Path, named: bool) -> Result<Result<String, String>> {
    let bytes = fs::read(path).map_err(|e| Error::io(path, e))?;
    match String::from_utf8(bytes) {
        Ok(text) => Ok(Ok(text)),
        Err(_) if named => Err(Error::NotText(path.to_path_buf())),
        Err(_) => Ok(Err(format!(
            "{}: skipped, {}",
            path.display(),
            Error::NOT_TEXT
        ))),
    }
}

/// What reading and checking each input needs.
struct Lint<'run> {
    ctx: &'run Ctx,
    checker: Checker<'run>,
    stdin: &'run Stdin,
    /// The files named on the command line, absolute.
    named: &'run HashSet<PathBuf>,
}

impl Lint<'_> {
    /// Reads one input, and checks it.
    fn read(&self, input: &Input) -> Result<Read> {
        use std::io::Read as _;

        let Lint {
            ctx, stdin, named, ..
        } = *self;
        let (display, path, source, format) = match input {
            Input::Stdin => {
                // A byte past the limit is enough to know it's too large.
                let mut bytes = Vec::new();
                io::stdin()
                    .take(walk::MAX_FILE_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|e| Error::io(STDIN_NAME, e))?;
                if bytes.len() as u64 > walk::MAX_FILE_BYTES {
                    return Err(Error::TooLarge(STDIN_NAME.into()));
                }
                let source =
                    String::from_utf8(bytes).map_err(|_| Error::NotText(STDIN_NAME.into()))?;
                (
                    stdin.display.clone(),
                    stdin.path.clone(),
                    source,
                    stdin.format,
                )
            }
            Input::File { path, format } => {
                let absolute = ctx.absolute(path);
                let source = match read_text(path, named.contains(&absolute))? {
                    Ok(source) => source,
                    Err(why) => return Ok(Read::Skipped(why)),
                };
                (ctx.display(path), Some(absolute), source, *format)
            }
        };
        self.checker
            .check(display, path, format, source, &Ignores::default())
            .map(|checked| Read::Linted(checked, format))
    }
}
