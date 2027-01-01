//! What a command loads before it runs: the config layers merged, and, for
//! a command that checks, the rules and the policy that applies them. It
//! also says which ignore lists a run reads, and which list a command can
//! write.
//!
//! [`Settings`] is the light part, for commands that need no rules, such
//! as `ignore`. [`Workspace`] adds the rules. Neither prints or writes:
//! what people should see comes back in `warnings`.

use std::collections::HashMap;
use std::fmt::{self, Display, Formatter};
use std::path::{Path, PathBuf};

use crate::check::{Checker, RunSettings};
use crate::config::{self, Config, RuleDir, Setting, Sourced};
use crate::ctx::{Ctx, ListScope};
use crate::error::{Error, Result};
use crate::ignores::{self, IgnoreFile, Ignores};
use crate::policy::Policy;
use crate::rules::{self, Compiled, RuleSet, RuleSource};

/// Where a command writes: `--global`, `--project`, or the default, which
/// is the project's list inside a project, and the global one outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScopeChoice {
    /// Neither flag.
    Default,
    /// `--global`.
    Global,
    /// `--project`.
    Project,
}

/// Whether a [`Workspace`]'s policy reads the ignore lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(clippy::exhaustive_enums, reason = "closed: read the lists or not")]
pub enum UseIgnores {
    /// Read the lists [`Settings::applied_scopes`] names.
    Yes,
    /// Read none, as `--no-ignores` asks.
    No,
}

/// The command or flag that writes an ignore list, so a refusal names what
/// people typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Writer {
    /// `ignore add`.
    Add,
    /// `ignore remove`.
    Remove,
    /// `ignore clear`.
    Clear,
    /// `ignore audit`.
    Audit,
    /// `ignore clean`.
    Clean,
    /// `--ignore-issues`.
    Issues,
    /// `--ignore-all`.
    All,
}

impl Writer {
    /// Whether naming a list outright writes to it, even where
    /// `inherit = false` leaves it out. The `ignore` commands let people
    /// choose a list; `--ignore-issues` and `--ignore-all` do not.
    fn names_scope(self) -> bool {
        !matches!(self, Writer::Issues | Writer::All)
    }

    /// What an error calls it.
    fn label(self) -> &'static str {
        match self {
            Writer::Add => "ignore add",
            Writer::Remove => "ignore remove",
            Writer::Clear => "ignore clear",
            Writer::Audit => "ignore audit",
            Writer::Clean => "ignore clean",
            Writer::Issues => "--ignore-issues",
            Writer::All => "--ignore-all",
        }
    }

    /// Why `scope` can't be written, naming this writer.
    fn refusal(self, settings: &Settings, scope: &ListScope) -> String {
        let list = list_name(scope);
        if matches!(self, Writer::Issues | Writer::All) {
            return format!(
                "{}: config sets `inherit = false`, which leaves {list} out of this run, so ignores there would never apply",
                self.label()
            );
        }
        let origin = settings.explicit.as_deref().map_or_else(
            || "config here".to_owned(),
            |file| file.display().to_string(),
        );
        if self == Writer::Add {
            return format!(
                "{origin} sets `inherit = false`, which leaves {list} out of runs with it, so ignores there wouldn't apply; pass --{} to add them anyway",
                scope.name()
            );
        }
        format!(
            "{}: {origin} sets `inherit = false`, which leaves {list} out of runs here, so ignores there wouldn't apply; pass --{} to write there anyway",
            self.label(),
            scope.name()
        )
    }
}

/// The list `choice` names, with `project` the project found above the
/// checked files or the working directory, never the working directory
/// itself. `--project` outside a project is an error. It doesn't read
/// config, so it never says a list is left out: see [`Settings::target`].
pub fn chosen_scope(project: Option<&Path>, choice: ScopeChoice) -> Result<ListScope> {
    match (choice, project) {
        (ScopeChoice::Global, _) => Ok(ListScope::Global),
        (ScopeChoice::Project, None) => Err(Error::Usage(
            "--project: no .proserunner/ here or above; run 'proserunner init' to start a project"
                .into(),
        )),
        (_, Some(root)) => Ok(ListScope::Project(root.to_path_buf())),
        (ScopeChoice::Default, None) => Ok(ListScope::Global),
    }
}

/// A project and its config: what a command that needs no rules loads.
#[derive(Debug)]
#[non_exhaustive]
pub struct Settings {
    /// The project's root, if there is one.
    pub project: Option<PathBuf>,
    /// The layers merged.
    pub config: Config,
    /// `--config`, which a reload reads again.
    explicit: Option<PathBuf>,
}

impl Settings {
    /// Merges the config layers for `project`, with `config_file`
    /// (`--config`) on top.
    pub fn load(
        ctx: &Ctx,
        project: Option<PathBuf>,
        config_file: Option<&Path>,
    ) -> Result<Settings> {
        let config = config::load(ctx, project.as_deref(), config_file)?;
        Ok(Settings {
            project,
            config,
            explicit: config_file.map(Path::to_path_buf),
        })
    }

    /// The ignore lists a run reads, after `inherit = false`.
    pub fn applied_scopes(&self, ctx: &Ctx) -> Vec<ListScope> {
        let mut scopes = Vec::new();
        if self.config.inherited.global && ctx.config_dir.is_some() {
            scopes.push(ListScope::Global);
        }
        if let Some(root) = self
            .project
            .as_ref()
            .filter(|_| self.config.inherited.project)
        {
            scopes.push(ListScope::Project(root.clone()));
        }
        scopes
    }

    /// Each applied list that exists, with its path as shown.
    pub fn ignore_lists(&self, ctx: &Ctx) -> Result<Vec<(String, IgnoreFile)>> {
        let mut lists = Vec::new();
        for scope in self.applied_scopes(ctx) {
            if let Some(file) = ignores::read(ctx, &scope)? {
                lists.push((ctx.display(&ignores::path(ctx, &scope)?), file));
            }
        }
        Ok(lists)
    }

    /// The ignore list to write, as [`chosen_scope`] finds it. A list
    /// that `inherit = false` leaves out of runs here is an error that
    /// names `writer`, unless `writer` chooses the list by name.
    pub fn target(&self, choice: ScopeChoice, writer: Writer) -> Result<ListScope> {
        let scope = chosen_scope(self.project.as_deref(), choice)?;
        let named = writer.names_scope() && choice != ScopeChoice::Default;
        if named || self.config.inherited.includes(&scope) {
            Ok(scope)
        } else {
            Err(Error::Usage(writer.refusal(self, &scope)))
        }
    }
}

/// What messages call an ignore list.
fn list_name(scope: &ListScope) -> String {
    format!("the {} ignore list", scope.name())
}

/// What a command that checks loads: [`Settings`], the rules, and the
/// policy that applies them.
#[derive(Debug)]
#[non_exhaustive]
pub struct Workspace {
    /// The project and its config.
    pub settings: Settings,
    /// The rules config names.
    pub rules: RuleSet,
    /// Config and ignores, for these rules.
    pub policy: Policy,
    /// Rule files that didn't load. A check still runs, and exits 2.
    pub broken_rules: usize,
    /// About rule files that didn't load, and rules loaded twice.
    pub warnings: Vec<Warning>,
    /// Whether the policy reads the ignore lists.
    ignores: UseIgnores,
}

impl Workspace {
    /// [`Settings::load`], then the rules and the policy. With no rules to
    /// check with, the error holds why each rule file didn't load.
    pub fn load(
        ctx: &Ctx,
        project: Option<PathBuf>,
        config_file: Option<&Path>,
        ignores: UseIgnores,
    ) -> Result<Workspace> {
        let settings = Settings::load(ctx, project, config_file)?;
        let mut sources = Vec::new();
        for dir in &settings.config.rules.value {
            match dir {
                RuleDir::Builtin => sources.extend(rules::builtin()),
                RuleDir::Dir { path, prefix } => {
                    sources.extend(dir_rules(ctx, path, prefix, &settings.config.rules.origin)?)
                }
            }
        }
        let twins = twins(&sources);
        let Loaded {
            rules,
            broken,
            mut warnings,
        } = compile(sources)?;
        let policy = policy(ctx, &settings, &rules, ignores).map_err(|e| after(&warnings, e))?;
        for (first, second) in &twins {
            let on = |id: &str| {
                rules
                    .rules()
                    .iter()
                    .any(|r| r.id == id && policy.level(r.index).is_some())
            };
            if on(first) && on(second) {
                warnings.push(Warning::Twin {
                    first: first.clone(),
                    second: second.clone(),
                });
            }
        }
        Ok(Workspace {
            settings,
            rules,
            policy,
            broken_rules: broken,
            warnings,
            ignores,
        })
    }

    /// A checker with these rules and their policy.
    pub fn checker<'run>(&'run self, settings: &'run RunSettings) -> Checker<'run> {
        Checker::paired(&self.rules, &self.policy, settings)
    }

    /// The policy with the ignore lists as they are now, for after a
    /// command wrote to one: it hides what the next run's will.
    pub fn reread_policy(&self, ctx: &Ctx) -> Result<Policy> {
        policy(ctx, &self.settings, &self.rules, self.ignores)
    }

    /// Writes `level` for `id`, a rule's id or a `source/*` pattern, into
    /// the config at `scope`, then reads config again to say which setting
    /// wins here.
    pub fn set_rule_level(
        &self,
        ctx: &Ctx,
        scope: &ListScope,
        id: &str,
        level: Setting,
    ) -> Result<LevelChange> {
        let changed = config::edit::write(ctx, scope, id, level)?;
        let settings = &self.settings;
        let config = config::load(
            ctx,
            settings.project.as_deref(),
            settings.explicit.as_deref(),
        )?;
        let wins = match config.rule_settings(id).level {
            Some(set) if set.value == level => Wins::Written,
            Some(set) => Wins::Other(set),
            None => Wins::LeftOut,
        };
        // A rule's own level wins over its source's pattern, in any file.
        let mut own_levels = Vec::new();
        if let Some(source) = config::pattern_source(id) {
            for rule in self.rules.find_source(source).unwrap_or_default() {
                let own = config.rule.get(&rule.id).and_then(|s| s.level.as_ref());
                if let Some(own) = own.filter(|own| own.value != level) {
                    own_levels.push((rule.id.clone(), own.clone()));
                }
            }
        }
        Ok(LevelChange {
            changed,
            wins,
            own_levels,
        })
    }
}

/// The policy for `rules`: config, and the ignore lists `settings` applies
/// when `ignores` says to read them.
fn policy(ctx: &Ctx, settings: &Settings, rules: &RuleSet, ignores: UseIgnores) -> Result<Policy> {
    let ignores = match ignores {
        UseIgnores::Yes => ignores::load(ctx, &settings.applied_scopes(ctx))?,
        UseIgnores::No => Ignores::default(),
    };
    Policy::try_new(&settings.config, rules, ignores)
}

/// What [`Workspace::set_rule_level`] did, and what wins.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct LevelChange {
    /// Whether the file changed: false when it already had the level.
    pub changed: bool,
    /// The level that applies here.
    pub wins: Wins,
    /// For a `source/*` pattern: each rule from the source whose own
    /// table sets another level, which wins over the pattern.
    pub own_levels: Vec<(String, Sourced<Setting>)>,
}

/// Which setting applies after a level is written.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Wins {
    /// The one written.
    Written,
    /// Another layer's, which wins over it.
    Other(Sourced<Setting>),
    /// None: `inherit = false` leaves the written file out of runs here.
    LeftOut,
}

/// Rules compiled, as [`compile`] gives them.
#[derive(Debug)]
#[non_exhaustive]
pub struct Loaded {
    /// The rules that compiled.
    pub rules: RuleSet,
    /// How many rule files didn't.
    pub broken: usize,
    /// Why each didn't, and anything else compiling found.
    pub warnings: Vec<Warning>,
}

/// What loading rules has to say that doesn't stop a run.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Warning {
    /// A mistake in a rule file, which keeps the file from loading.
    Rule {
        /// The file, as shown, or `default/<name>` for a built-in.
        origin: String,
        /// What's wrong.
        message: String,
    },
    /// What compiling the rules found that loses nothing, such as patterns
    /// that run slower than they could.
    Note(String),
    /// Two rule files with the same text, both on.
    Twin {
        /// The id of the rule loaded first.
        first: String,
        /// The id of its copy.
        second: String,
    },
}

impl Warning {
    /// The warning for `error`, one a rule file didn't load with.
    fn of(error: &Error) -> Warning {
        match error {
            Error::Rule { origin, message } => Warning::Rule {
                origin: origin.clone(),
                message: message.clone(),
            },
            other => Warning::Note(other.to_string()),
        }
    }

    /// The error it is when loading stops, if it's a mistake.
    fn to_error(&self) -> Option<Error> {
        match self {
            Warning::Rule { origin, message } => Some(Error::rule(origin, message)),
            Warning::Note(_) | Warning::Twin { .. } => None,
        }
    }
}

impl Display for Warning {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Warning::Rule { origin, message } => write!(f, "{origin}: {message}"),
            Warning::Note(note) => f.write_str(note),
            Warning::Twin { first, second } => write!(
                f,
                "`{second}` is the same rule as `{first}`, so each issue they find is reported twice; turn one off, or take its directory out of `rules`"
            ),
        }
    }
}

/// Rule files with the same text, such as a built-in rule and a copy that
/// `rules export` made, by their ids, the first loaded first.
fn twins(sources: &[RuleSource<'_>]) -> Vec<(String, String)> {
    let mut first: HashMap<&str, &str> = HashMap::new();
    let mut out = Vec::new();
    for s in sources {
        match first.get(s.text.as_ref()) {
            Some(&id) => out.push((id.to_owned(), s.id.clone())),
            None => {
                first.insert(&s.text, &s.id);
            }
        }
    }
    out
}

/// The rule files in the directory at `path`, with ids under `prefix`
/// and origins as shown. A directory that doesn't exist is an error in
/// `origin`.
pub fn dir_rules(
    ctx: &Ctx,
    path: &Path,
    prefix: &str,
    origin: &str,
) -> Result<Vec<RuleSource<'static>>> {
    if !path.is_dir() {
        return Err(Error::config(
            origin,
            format!("the rule directory {} doesn't exist", ctx.display(path)),
        ));
    }
    let mut sources = rules::load_dir(path, prefix)?;
    for s in &mut sources {
        s.origin = ctx.display(Path::new(&s.origin));
    }
    Ok(sources)
}

/// `error`, after the mistakes among `warnings`, so a caller that stops at
/// it still shows them first. A note isn't a mistake, and a run that stops
/// doesn't need it.
fn after(warnings: &[Warning], error: Error) -> Error {
    let mut all: Vec<Error> = warnings.iter().filter_map(Warning::to_error).collect();
    if all.is_empty() {
        return error;
    }
    match error {
        Error::Several(errors) => all.extend(errors),
        one => all.push(one),
    }
    Error::Several(all)
}

/// Compiles rules, counting the files that don't load. With no rules to
/// check with, it's an error that holds each warning first.
pub fn compile(sources: Vec<RuleSource<'_>>) -> Result<Loaded> {
    let Compiled {
        rules,
        errors,
        warnings: compiled,
        ..
    } = RuleSet::compile(sources);
    let mut warnings: Vec<Warning> = errors
        .iter()
        .flat_map(Error::each)
        .map(Warning::of)
        .collect();
    warnings.extend(compiled.into_iter().map(Warning::Note));
    if rules.is_empty() {
        return Err(after(
            &warnings,
            Error::Usage("no rules to check with".into()),
        ));
    }
    Ok(Loaded {
        rules,
        broken: errors.len(),
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    /// A project at `work/`, with a home and its config directory, none
    /// of them the real ones.
    struct Temp {
        dir: TempDir,
        ctx: Ctx,
    }

    impl Temp {
        fn new() -> Temp {
            let dir = tempfile::tempdir().unwrap();
            let work = dir.path().join("work");
            fs::create_dir_all(work.join(".git")).unwrap();
            let ctx = Ctx::new(work, Some(dir.path().join("home")), None, false);
            Temp { dir, ctx }
        }

        fn write(&self, rel: &str, text: &str) -> PathBuf {
            let path = self.dir.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        fn settings(&self, config_file: Option<&Path>) -> Settings {
            Settings::load(&self.ctx, self.ctx.project(), config_file).unwrap()
        }

        fn workspace(&self) -> Workspace {
            Workspace::load(&self.ctx, self.ctx.project(), None, UseIgnores::Yes).unwrap()
        }

        fn project(&self) -> ListScope {
            ListScope::Project(self.ctx.project().unwrap())
        }
    }

    const USER: &str = "home/.config/proserunner/config.toml";
    const PROJECT: &str = "work/.proserunner/config.toml";

    #[test]
    fn a_project_reads_and_writes_both_lists() {
        let t = Temp::new();
        t.write(PROJECT, "schema = 1\n");
        let s = t.settings(None);
        assert_eq!(s.applied_scopes(&t.ctx), [ListScope::Global, t.project()]);
        assert_eq!(
            s.target(ScopeChoice::Default, Writer::Add).unwrap(),
            t.project()
        );
        assert_eq!(
            s.target(ScopeChoice::Global, Writer::Add).unwrap(),
            ListScope::Global
        );
    }

    #[test]
    fn a_projects_inherit_false_leaves_out_the_global_list() {
        let t = Temp::new();
        t.write(PROJECT, "schema = 1\ninherit = false\n");
        let s = t.settings(None);
        assert_eq!(s.applied_scopes(&t.ctx), [t.project()]);
        assert_eq!(
            s.target(ScopeChoice::Default, Writer::Add).unwrap(),
            t.project()
        );
        assert_eq!(
            s.target(ScopeChoice::Global, Writer::Issues)
                .unwrap_err()
                .to_string(),
            "--ignore-issues: config sets `inherit = false`, which leaves the global ignore list out of this run, so ignores there would never apply"
        );
    }

    #[test]
    fn an_explicit_inherit_false_leaves_out_both_lists() {
        let t = Temp::new();
        t.write(PROJECT, "schema = 1\n");
        let strict = t.write("work/strict.toml", "schema = 1\ninherit = false\n");
        let s = t.settings(Some(&strict));
        assert!(s.applied_scopes(&t.ctx).is_empty());
        assert_eq!(
            s.target(ScopeChoice::Default, Writer::Remove)
                .unwrap_err()
                .to_string(),
            format!(
                "ignore remove: {} sets `inherit = false`, which leaves the project ignore list out of runs here, so ignores there wouldn't apply; pass --project to write there anyway",
                strict.display()
            )
        );
    }

    #[test]
    fn project_without_a_project_is_an_error() {
        let t = Temp::new();
        let s = t.settings(None);
        assert!(s.project.is_none());
        assert!(s.target(ScopeChoice::Project, Writer::Add).is_err());
        assert_eq!(
            s.target(ScopeChoice::Default, Writer::Add).unwrap(),
            ListScope::Global
        );
    }

    #[test]
    fn ignore_lists_are_the_applied_ones_that_exist() {
        let t = Temp::new();
        t.write(PROJECT, "schema = 1\n");
        t.write(
            "work/.proserunner/ignores.toml",
            "schema = 1\naccept = [\"synergy\"]\n",
        );
        let lists = t.settings(None).ignore_lists(&t.ctx).unwrap();
        let shown: Vec<(&str, &[String])> = lists
            .iter()
            .map(|(path, file)| (path.as_str(), file.accept.as_slice()))
            .collect();
        assert_eq!(
            shown,
            [(
                ".proserunner/ignores.toml",
                ["synergy".to_owned()].as_slice()
            )]
        );
    }

    #[test]
    fn setting_a_level_says_when_another_layer_wins() {
        let t = Temp::new();
        t.write(
            PROJECT,
            "schema = 1\n[rule.\"default/jargon\"]\nlevel = \"error\"\n",
        );
        let w = t.workspace();
        let change = w
            .set_rule_level(&t.ctx, &ListScope::Global, "default/jargon", Setting::Off)
            .unwrap();
        assert!(change.changed);
        match change.wins {
            Wins::Other(set) => {
                assert_eq!(set.value, Setting::Error);
                assert_eq!(set.origin, ".proserunner/config.toml");
            }
            wins => panic!("{wins:?}"),
        }
        assert!(change.own_levels.is_empty());

        // Again: no change, and the project still wins.
        let again = w
            .set_rule_level(&t.ctx, &ListScope::Global, "default/jargon", Setting::Off)
            .unwrap();
        assert!(!again.changed);

        let mine = w
            .set_rule_level(&t.ctx, &t.project(), "default/hedging", Setting::Off)
            .unwrap();
        assert!(matches!(mine.wins, Wins::Written), "{:?}", mine.wins);
    }

    #[test]
    fn a_rules_own_level_wins_over_its_sources_pattern() {
        let t = Temp::new();
        t.write(
            PROJECT,
            "schema = 1\n[rule.\"default/jargon\"]\nlevel = \"error\"\n",
        );
        let w = t.workspace();
        let change = w
            .set_rule_level(&t.ctx, &t.project(), "default/*", Setting::Hint)
            .unwrap();
        assert!(matches!(change.wins, Wins::Written), "{:?}", change.wins);
        let own: Vec<(&str, Setting)> = change
            .own_levels
            .iter()
            .map(|(id, set)| (id.as_str(), set.value))
            .collect();
        assert_eq!(own, [("default/jargon", Setting::Error)]);
    }

    #[test]
    fn a_level_in_a_file_inherit_false_leaves_out_never_wins() {
        let t = Temp::new();
        t.write(PROJECT, "schema = 1\ninherit = false\n");
        let w = t.workspace();
        let change = w
            .set_rule_level(&t.ctx, &ListScope::Global, "default/hedging", Setting::Off)
            .unwrap();
        assert!(matches!(change.wins, Wins::LeftOut), "{:?}", change.wins);
        assert!(t.dir.path().join(USER).exists());
    }

    #[test]
    fn twins_warn_only_when_both_are_on() {
        let t = Temp::new();
        let copy = rules::builtin_files()
            .iter()
            .find(|f| f.stem == "jargon")
            .unwrap();
        t.write("work/mine/jargon.toml", copy.text);
        let config = "schema = 1\nrules = [\"default\", \"mine\"]\n";
        t.write(PROJECT, config);
        let warnings = t.workspace().warnings;
        assert_eq!(
            warnings,
            [Warning::Twin {
                first: "default/jargon".into(),
                second: "mine/jargon".into(),
            }]
        );

        t.write(
            PROJECT,
            &format!("{config}[rule.\"mine/jargon\"]\nlevel = \"off\"\n"),
        );
        assert!(t.workspace().warnings.is_empty());
    }

    #[test]
    fn no_rules_is_an_error_with_why_each_file_didnt_load() {
        let sources = [RuleSource::new("mine/broken", "schema = 1\nwords = [")];
        let e = compile(sources.into_iter().collect()).unwrap_err();
        let lines: Vec<String> = e.each().iter().map(Error::to_string).collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("mine/broken"), "{lines:?}");
        assert_eq!(lines[1], "no rules to check with");
    }
}
