//! The merged result: every layer over the built-in defaults, each value
//! with the file that set it.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{Paths, Setting};
use crate::ctx::ListScope;
use crate::format::Output;
use crate::rules::{self, DEFAULT_SOURCE, Level};
use crate::scan::{self, Format};

/// The origin of a value no layer set.
const BUILT_IN: &str = "built-in default";

/// A merged value and the file that set it.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Sourced<T> {
    /// The setting, as merged.
    pub value: T,
    /// The file that set it, as shown to people, or "built-in default".
    pub origin: String,
}

impl<T> Sourced<T> {
    pub(super) fn new(value: T, origin: &str) -> Self {
        Sourced {
            value,
            origin: origin.to_owned(),
        }
    }

    /// Takes `value`, from the file `origin`, when that file gives one.
    pub(super) fn replace(&mut self, value: Option<T>, origin: &str) {
        if let Some(value) = value {
            *self = Sourced::new(value, origin);
        }
    }

    pub(super) fn built_in(value: T) -> Self {
        Sourced::new(value, BUILT_IN)
    }
}

/// A resolved `rules` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(clippy::exhaustive_enums, reason = "closed: built-in rules or a path")]
pub enum RuleDir {
    /// The built-in rules.
    Builtin,
    /// A directory of rule files.
    Dir {
        /// Absolute.
        path: PathBuf,
        /// The first part of its rules' ids.
        prefix: String,
    },
}

impl RuleDir {
    /// The first part of its rules' ids: `default` for the built-in rules.
    pub fn prefix(&self) -> &str {
        match self {
            RuleDir::Builtin => DEFAULT_SOURCE,
            RuleDir::Dir { prefix, .. } => prefix,
        }
    }
}

/// A rule's `[rule."…"]` tables, merged.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct RuleSettings {
    /// Its level, or `off`; `None` when no layer sets one.
    pub level: Option<Sourced<Setting>>,
    /// Its matches not to report, normalized like matches.
    pub accept: Vec<Sourced<String>>,
}

/// An `[[overrides]]` entry, with its paths compiled.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Override {
    /// The file it's in, as shown to people.
    pub origin: String,
    /// The files it applies to.
    pub paths: Paths,
    /// Matches no rule reports in these files, normalized like matches.
    pub accept: Vec<String>,
    /// Rule settings for these files, by id.
    pub rule: BTreeMap<String, RuleSettings>,
}

/// A `[formats]` row: the files one pattern matches, and their format.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct FormatRow {
    /// The row's pattern.
    pub paths: Paths,
    /// The format its files are read as.
    pub format: Format,
}

/// Which scopes' ignore lists apply, after `inherit = false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Inherited {
    /// Whether the user's ignore list applies.
    pub global: bool,
    /// Whether the project's ignore list applies.
    pub project: bool,
}

impl Inherited {
    /// Every list applies: nothing says `inherit = false`.
    pub(super) const ALL: Inherited = Inherited {
        global: true,
        project: true,
    };

    /// Whether `scope`'s ignore list applies.
    pub fn includes(self, scope: &ListScope) -> bool {
        match scope {
            ListScope::Global => self.global,
            ListScope::Project(_) => self.project,
        }
    }
}

/// Every layer merged over the built-in defaults: what a run uses, each
/// setting with the file that set it.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Config {
    /// The files merged, lowest first, as shown to people.
    pub files: Vec<String>,
    /// Which ignore lists apply.
    pub inherited: Inherited,
    /// Where rules come from.
    pub rules: Sourced<Vec<RuleDir>>,
    /// The least serious level that makes a run exit 1.
    pub fail_on: Sourced<Level>,
    /// Matches no rule reports, normalized like matches.
    pub accept: Vec<Sourced<String>>,
    /// Regexes for text no rule sees.
    pub mask: Vec<Sourced<String>>,
    /// Files not to check.
    pub exclude: Paths,
    /// Whether quoted text is checked.
    pub quoted_text: Sourced<bool>,
    /// Whether code blocks are checked.
    pub code_blocks: Sourced<bool>,
    /// `check.comments`.
    pub comments: Sourced<bool>,
    /// The front matter keys whose strings are checked.
    pub front_matter: Sourced<Vec<Cow<'static, str>>>,
    /// How issues are printed when `--output` doesn't say.
    pub output: Sourced<Output>,
    /// In order: a later row wins.
    pub formats: Vec<FormatRow>,
    /// Settings for each rule, by id.
    pub rule: BTreeMap<String, RuleSettings>,
    /// In order: a later one wins.
    pub overrides: Vec<Override>,
}

impl Override {
    /// The settings this override has for rule `id`, as
    /// [`Config::rule_settings`] finds them.
    pub fn rule_settings(&self, id: &str) -> RuleSettings {
        settings_for(&self.rule, id)
    }
}

impl Config {
    /// The settings for rule `id`: its own `[rule."…"]` table over its
    /// source's `[rule."source/*"]`. A level from the pattern names it in
    /// its origin.
    pub fn rule_settings(&self, id: &str) -> RuleSettings {
        settings_for(&self.rule, id)
    }

    /// The format of the file at `path` (absolute): the last `[formats]`
    /// row that matches it, else its extension's. `None` when proserunner
    /// doesn't read it.
    pub fn format_of(&self, path: &Path) -> Option<Format> {
        self.mapped(path).or_else(|| Format::of(path))
    }

    /// Whether a `[formats]` row says how to read the file at `path`
    /// (absolute).
    pub fn maps(&self, path: &Path) -> bool {
        self.mapped(path).is_some()
    }

    /// What the last `[formats]` row that matches `path` says.
    fn mapped(&self, path: &Path) -> Option<Format> {
        self.formats
            .iter()
            .rev()
            .find(|row| row.paths.is_match(path))
            .map(|row| row.format)
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            files: Vec::new(),
            inherited: Inherited::ALL,
            rules: Sourced::built_in(vec![RuleDir::Builtin]),
            fail_on: Sourced::built_in(Level::Warning),
            accept: Vec::new(),
            mask: Vec::new(),
            exclude: Paths::default(),
            quoted_text: Sourced::built_in(false),
            code_blocks: Sourced::built_in(false),
            comments: Sourced::built_in(false),
            front_matter: Sourced::built_in(scan::FRONT_MATTER.to_vec()),
            output: Sourced::built_in(Output::default()),
            formats: Vec::new(),
            rule: BTreeMap::new(),
            overrides: Vec::new(),
        }
    }
}

/// The source a `[rule."source/*"]` key stands for, or `None` when the key
/// isn't one.
pub fn pattern_source(key: &str) -> Option<&str> {
    key.strip_suffix("/*")
        .filter(|source| !source.is_empty() && !source.contains(['/', '*']))
}

/// The settings for rule `id` in `tables`: its own `[rule."…"]` table
/// over its source's `[rule."source/*"]`. A level from the pattern names
/// it in its origin.
fn settings_for(tables: &BTreeMap<String, RuleSettings>, id: &str) -> RuleSettings {
    let source = rules::id_source(id);
    let pattern = format!("{source}/*");
    let shared = tables.get(&pattern);
    let own = tables.get(id);
    let level = own.and_then(|s| s.level.clone()).or_else(|| {
        let level = shared?.level.as_ref()?;
        Some(Sourced::new(
            level.value,
            &format!("{}, by [rule.\"{pattern}\"]", level.origin),
        ))
    });
    let accept = shared
        .into_iter()
        .chain(own)
        .flat_map(|s| s.accept.iter().cloned())
        .collect();
    RuleSettings { level, accept }
}
