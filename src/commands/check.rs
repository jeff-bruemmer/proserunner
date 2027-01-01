//! `check`: walk, read, lint, apply policy, report. Also
//! `--ignore-issues` and `--ignore-all`, which ignore what a check finds.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use proserunner::check::{Checked, Checker, RunSettings, Warning};
use proserunner::config::{self, Config};
use proserunner::ctx::Ctx;
use proserunner::format::Output;
use proserunner::reading;
use proserunner::report::{self, Document, Position, Report, Unchecked};
use proserunner::rules::{Level, RuleIndex, RuleSet};
use proserunner::scan::{Format, Problem};
use proserunner::walk::{self, Filters, FormatOf, Input};
use proserunner::workspace::{UseIgnores, Workspace};
use proserunner::{Error, Result};
use proserunner::{english, format};

use super::last_run;
use super::setup;
use super::{EXIT_ERROR, EXIT_ISSUES, EXIT_OK, console, ignore_by_number};
use crate::cli::{self, CheckArgs};

pub(crate) fn check(ctx: &Ctx, args: &CheckArgs, config_file: Option<&Path>) -> Result<u8> {
    let start = Instant::now();
    let paths = paths(args)?;
    let reads_stdin = paths.iter().any(|p| p.as_os_str() == walk::STDIN);
    let ignoring = ignore_by_number::Request::from_args(args, reads_stdin)?;

    let checked = paths
        .iter()
        .chain(&args.stdin_filename)
        .map(PathBuf::as_path);
    let ignores = if args.no_ignores {
        UseIgnores::No
    } else {
        UseIgnores::Yes
    };
    let workspace = setup::workspace(ctx, ctx.project_for(checked)?, config_file, ignores)?;
    let config = &workspace.settings.config;
    let plan = Plan::try_new(args, config, &workspace.rules)?;

    let stdin = stdin_as(ctx, args, &|p| config.format_of(p))?;
    let inputs = inputs(ctx, args, config, &paths, plan.comments)?;
    let reader = reading::Files::new(ctx, &stdin);
    let checker = workspace.checker(&plan.settings);
    let (mut documents, unchecked) = check_all(&reader, &checker, &inputs);

    let run = ignore_by_number::Run {
        ctx,
        workspace: &workspace,
        settings: &plan.settings,
        key: last_run::Key::new(ctx, &paths, args.stdin_filename.as_deref()),
    };
    if let Some(request) = &ignoring {
        documents = run.ignore(request, documents, &unchecked)?;
    }
    let mut report = report::build(&workspace.rules, &documents);
    report.unchecked = unchecked;
    // With nothing checked, the errors above say it all, and the numbers a
    // person saw last are still the last run's.
    let all_failed = report.files.is_empty() && !report.unchecked.is_empty();
    if !all_failed {
        run.remember(&report);
    }
    let output = plan.output;
    if output.has_styles() && console::wants_styles() {
        console::styled_stdout(|out| format::write_styled(out, &report, output, &ctx.cwd))?;
    } else {
        console::stdout(|out| format::write(out, &report, output, &ctx.cwd))?;
    }
    if output.has_summary() && !all_failed {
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
    Ok(exit_status(broken_rules(&workspace), &report, plan.fail_on))
}

/// What the command line and config decide before anything is read.
struct Plan {
    /// How issues are printed.
    output: Output,
    /// How documents are read, and which issues are kept.
    settings: RunSettings,
    /// Whether a directory walk finds source code, for its comments.
    comments: bool,
    /// The least serious level that makes the run exit 1.
    fail_on: Level,
}

impl Plan {
    /// Config's settings, with `args` over them. A flag that the output
    /// can't honor, or a `--rule` that names none, is an error.
    fn try_new(args: &CheckArgs, config: &Config, rules: &RuleSet) -> Result<Plan> {
        let output = args.output.unwrap_or(config.output.value);
        if args.show_suppressed && !SHOWS_SUPPRESSED.contains(&output) {
            return Err(Error::Usage(format!(
                "--show-suppressed works with -o group, plain and json, not -o {output}"
            )));
        }
        let mut settings = RunSettings::try_new(config)?;
        settings.quoted_text =
            cli::switch(args.quoted_text, args.no_quoted_text, settings.quoted_text);
        settings.code_blocks =
            cli::switch(args.code_blocks, args.no_code_blocks, settings.code_blocks);
        settings.keep.only = only_rules(rules, &args.rules)?;
        settings.keep.suppressed = args.show_suppressed;
        Ok(Plan {
            output,
            settings,
            comments: cli::switch(args.comments, args.no_comments, config.comments.value),
            fail_on: args.fail_on.unwrap_or(config.fail_on.value),
        })
    }
}

/// The inputs that `paths` name, warning of what the walk skipped.
/// `comments` is whether a directory walk finds source code.
fn inputs(
    ctx: &Ctx,
    args: &CheckArgs,
    config: &Config,
    paths: &[PathBuf],
    comments: bool,
) -> Result<Vec<Input>> {
    use std::io::IsTerminal as _;

    let exclude = config.exclude.and(ctx, &args.exclude, "--exclude")?;
    let format_of = |p: &Path| config.format_of(p);
    let finds_code = |p: &Path| !args.no_comments && (comments || config.maps(p));
    let mut filters = Filters::new(&ctx.cwd, &format_of);
    filters.finds_code = &finds_code;
    filters.exclude = Some(&exclude);
    filters.force = args.force_exclude;
    filters.stdin_name = args.stdin_filename.as_deref();
    let walk = walk::inputs(paths, filters)?;
    for skipped in &walk.skipped {
        console::warn(skipped);
    }
    if walk.inputs.contains(&Input::Stdin) && io::stdin().is_terminal() {
        console::status(ctx, "Reading from standard input; press Ctrl-D to finish.");
    }
    Ok(walk.inputs)
}

/// Reads and checks each of `inputs`, warning of what each has to say.
/// Returns the documents checked, and the inputs that weren't: one
/// input's mistake doesn't hide what the others hold.
fn check_all(
    reader: &reading::Files<'_>,
    checker: &Checker<'_>,
    inputs: &[Input],
) -> (Vec<Document>, Vec<Unchecked>) {
    use rayon::iter::{IntoParallelRefIterator as _, ParallelIterator as _};

    let check = |input: &Input| check_input(reader, checker, input);
    let results: Vec<Result<CheckedInput>> = match inputs {
        // Starting the thread pool costs more than checking most files.
        [input] => vec![check(input)],
        inputs => inputs.par_iter().map(check).collect(),
    };
    let mut documents: Vec<Document> = Vec::new();
    let mut unchecked: Vec<Unchecked> = Vec::new();
    for (input, result) in inputs.iter().zip(results) {
        match result {
            Ok(CheckedInput::Checked(checked)) => {
                let display = &checked.document.source.display;
                if let Some(why) = checked.problem.as_ref().and_then(read_as) {
                    console::warn(format_args!("{display}: {why}"));
                }
                for w in &checked.warnings {
                    let Position { line, column, .. } = w.position;
                    console::warn(format_args!("{display}:{line}:{column}: {}", gave_up(w)));
                }
                documents.push(checked.document);
            }
            Ok(CheckedInput::Skipped(why)) => console::warn(&why),
            Err(e) => {
                let message = e.to_string();
                console::warn(&message);
                let (file, path) = reader.name(input);
                unchecked.push(Unchecked::new(file, path, message));
            }
        }
    }
    (documents, unchecked)
}

/// The run's exit status: an error when rule files didn't load
/// (`broken_rules`) or an input wasn't checked, else whether an issue is
/// at `fail_on` or above.
fn exit_status(broken_rules: bool, report: &Report<'_>, fail_on: Level) -> u8 {
    if broken_rules || !report.unchecked.is_empty() {
        return EXIT_ERROR;
    }
    let fails = report.issues.iter().any(|i| i.level >= fail_on);
    if fails { EXIT_ISSUES } else { EXIT_OK }
}

/// The output formats that show hidden issues.
const SHOWS_SUPPRESSED: [Output; 3] = [Output::Group, Output::Plain, Output::Json];

/// That a document was read as another format, and why, if it was.
pub(super) fn read_as(problem: &Problem) -> Option<String> {
    match problem {
        Problem::ReadAs { format, why } => {
            Some(format!("read as {}, because {why}", format.name()))
        }
        _ => None,
    }
}

/// `w` as one line, for the block at its position, saying how many other
/// blocks its pattern gave up in too.
pub(super) fn gave_up(w: &Warning) -> String {
    let others = match w.others {
        0 => String::new(),
        n => format!(" and {}", english::count(n, "other block")),
    };
    format!(
        "`{}` gave up on the pattern `{}` in this block{others} (too much backtracking), so it may have missed issues there",
        w.rule, w.pattern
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
        console::warn(format_args!(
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
    let unchecked = report.unchecked.len();
    if unchecked > 0 {
        let were = if unchecked == 1 { "wasn't" } else { "weren't" };
        lines.push(format!(
            "{} {were} checked (see above).",
            english::count(unchecked, "file")
        ));
    }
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

/// Standard input as `--stdin-filename` and `--stdin-format` say: the
/// format given, else the file name's, else Markdown.
fn stdin_as(ctx: &Ctx, args: &CheckArgs, format_of: FormatOf<'_>) -> Result<reading::Stdin> {
    let Some(name) = &args.stdin_filename else {
        return Ok(reading::Stdin::new(
            reading::STDIN_NAME,
            None,
            args.stdin_format.unwrap_or(Format::Markdown),
        ));
    };
    let path = ctx.absolute(name);
    let format = args
        .stdin_format
        .or_else(|| format_of(&path))
        .ok_or_else(|| {
            Error::Usage(format!(
                "--stdin-filename: {}; --stdin-format chooses one",
                Error::Unsupported(name.clone())
            ))
        })?;
    Ok(reading::Stdin::new(ctx.display(name), Some(path), format))
}

/// An input checked, or skipped with the reason.
enum CheckedInput {
    Checked(Checked),
    Skipped(String),
}

/// Reads one input, and checks its text.
fn check_input(
    reader: &reading::Files<'_>,
    checker: &Checker<'_>,
    input: &Input,
) -> Result<CheckedInput> {
    match reader.read(input)? {
        reading::Read::Text(source) => {
            let mut checked = checker.check(source)?;
            checked.document.forget_unneeded_source();
            Ok(CheckedInput::Checked(checked))
        }
        reading::Read::Skipped(why) => Ok(CheckedInput::Skipped(why)),
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use proserunner::ignores::Ignores;
    use proserunner::policy::Policy;
    use proserunner::rules;
    use proserunner::source::Source;

    use super::*;
    use crate::cli::Cli;

    fn args(flags: &[&str]) -> CheckArgs {
        let line = ["proserunner", "a.md"].iter().chain(flags);
        Cli::try_parse_from(line).map(|cli| cli.check).unwrap()
    }

    fn builtin() -> RuleSet {
        RuleSet::compile(rules::builtin()).rules
    }

    fn plan(flags: &[&str]) -> Result<Plan> {
        Plan::try_new(&args(flags), &Config::default(), &builtin())
    }

    #[test]
    fn config_decides_what_no_flag_does() {
        let config = Config::default();
        let plan = plan(&[]).unwrap();
        assert_eq!(plan.output, config.output.value);
        assert_eq!(plan.fail_on, config.fail_on.value);
        assert_eq!(plan.comments, config.comments.value);
        assert_eq!(plan.settings.quoted_text, config.quoted_text.value);
        assert!(plan.settings.keep.only.is_none());
    }

    #[test]
    fn flags_win_over_config() {
        let flags = [
            "--quoted-text",
            "--comments",
            "-o",
            "json",
            "--fail-on",
            "error",
        ];
        let plan = plan(&flags).unwrap();
        assert!(plan.settings.quoted_text && plan.comments);
        assert_eq!(plan.output, Output::Json);
        assert_eq!(plan.fail_on, Level::Error);
    }

    #[test]
    fn rule_keeps_only_the_rules_it_names() {
        let only = plan(&["--rule", "hedging"]).unwrap().settings.keep.only;
        let hedging = builtin().find("default/hedging").unwrap().index;
        assert_eq!(only, Some(HashSet::from([hedging])));
        let e = plan(&["--rule", "hedgin"]).err().unwrap().to_string();
        assert!(e.starts_with("--rule: no rule has the id `hedgin`"), "{e}");
    }

    #[test]
    fn show_suppressed_needs_an_output_that_shows_them() {
        assert!(plan(&["--show-suppressed", "-o", "json"]).is_ok());
        let e = plan(&["--show-suppressed", "-o", "table"]).err().unwrap();
        assert!(e.to_string().ends_with("not -o table"), "{e}");
    }

    #[test]
    fn the_exit_status_is_the_worst_of_what_happened() {
        let rules = builtin();
        let config = Config::default();
        let settings = RunSettings::try_new(&config).unwrap();
        let policy = Policy::try_new(&config, &rules, Ignores::default()).unwrap();
        let checker = Checker::try_new(&rules, &policy, &settings).unwrap();
        let source = Source::new("a.md", None, Format::Markdown, "We utilize it.\n");
        let documents = [checker.check(source).unwrap().document];
        let mut report = report::build(&rules, &documents);
        let found = report.issues.iter().map(|i| i.level).max().unwrap();

        assert_eq!(exit_status(false, &report, found), EXIT_ISSUES);
        assert_eq!(exit_status(true, &report, found), EXIT_ERROR);
        if found < Level::Error {
            assert_eq!(exit_status(false, &report, Level::Error), EXIT_OK);
        }
        report.unchecked = vec![Unchecked::new("b.md", None, "unread")];
        assert_eq!(exit_status(false, &report, found), EXIT_ERROR);
    }
}
