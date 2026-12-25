//! Checks one document: scan, lint and policy, from source text to a
//! [`Document`]. Pure.
//!
//! The binary, editors and tests check text the same way: make
//! [`RunSettings`] from config, change what a command line changes, and
//! give each document to a [`Checker`].

use std::collections::HashSet;
use std::path::PathBuf;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::lint::{self, Exhausted};
use crate::policy::{Keep, Policy};
use crate::report::{Document, Position};
use crate::rules::{RuleIndex, RuleSet};
use crate::scan::{Format, Mask, Options};

/// How a run reads documents, and what it keeps of their issues: config,
/// with the command line over it.
#[derive(Debug)]
#[non_exhaustive]
pub struct RunSettings {
    /// Check quoted text too.
    pub quoted_text: bool,
    /// Check code blocks too.
    pub code_blocks: bool,
    /// Config `mask` patterns, compiled.
    pub mask: Mask,
    /// The front matter keys whose strings are prose.
    pub front_matter: Vec<String>,
    /// The rules whose issues are kept; `None` keeps every rule's.
    pub only: Option<HashSet<RuleIndex>>,
    /// Whether [`Document::suppressed`] holds the issues the policy hid.
    /// Off by default, since it costs a copy of each one.
    pub keep_suppressed: bool,
}

impl RunSettings {
    /// Config's settings. A `mask` pattern that doesn't compile is an
    /// error.
    pub fn try_new(config: &Config) -> Result<RunSettings> {
        let mask = Mask::try_new(config.mask.iter().map(|m| &m.value)).map_err(Error::Usage)?;
        Ok(RunSettings {
            quoted_text: config.quoted_text.value,
            code_blocks: config.code_blocks.value,
            mask,
            front_matter: config.front_matter.value.clone(),
            only: None,
            keep_suppressed: false,
        })
    }
}

/// Checks documents with one rule set, policy and settings.
#[derive(Debug)]
pub struct Checker<'run> {
    rules: &'run RuleSet,
    policy: &'run Policy,
    settings: &'run RunSettings,
    /// `settings.front_matter`, as scan options take it.
    front_matter: Vec<&'run str>,
}

/// A pattern that gave up.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Warning {
    /// The document's path as shown.
    pub display: String,
    /// The rule whose pattern gave up.
    pub rule: String,
    /// The pattern as written.
    pub pattern: String,
    /// Where the first block where it gave up starts.
    pub position: Position,
    /// How many other blocks it gave up in.
    pub others: usize,
}

/// A document checked, and what to warn about.
#[derive(Debug)]
#[non_exhaustive]
pub struct Checked {
    /// The document, with the issues the policy kept, and those it hid
    /// when the policy keeps them.
    pub document: Document,
    /// One for each pattern that gave up.
    pub warnings: Vec<Warning>,
}

impl<'run> Checker<'run> {
    /// A checker; `policy` must be made for `rules`.
    pub fn new(rules: &'run RuleSet, policy: &'run Policy, settings: &'run RunSettings) -> Self {
        Checker {
            rules,
            policy,
            settings,
            front_matter: settings.front_matter.iter().map(String::as_str).collect(),
        }
    }

    /// Scans, lints and applies the policy to one document. `display` is
    /// its path as shown, and `path` is absolute, so config and ignores
    /// for it apply; `None` for standard input. An inline control comment
    /// that names an unknown rule is an [`Error::Control`] at
    /// `display:line:col`.
    pub fn check(
        &self,
        display: String,
        path: Option<PathBuf>,
        format: Format,
        source: String,
    ) -> Result<Checked> {
        let settings = self.settings;
        let options = Options {
            quoted_text: settings.quoted_text,
            code_blocks: settings.code_blocks,
            mask: Some(&settings.mask),
            front_matter: &self.front_matter,
        };

        let keep = Keep {
            only: settings.only.as_ref(),
            suppressed: settings.keep_suppressed,
        };
        let linted = lint::document(self.rules, format, &source, options);
        let mut document = Document::new(display, path, source, Vec::new());
        let applied = self
            .policy
            .apply(
                document.path.as_deref(),
                &document.source,
                linted,
                document.index(),
                keep,
            )
            .map_err(|e| {
                let at = document.index().position(&document.source, e.at);
                Error::Control {
                    origin: format!("{}:{}:{}", document.display, at.line, at.column),
                    message: e.message,
                }
            })?;
        let warnings = exhausted_warnings(self.rules, &document, &applied.exhausted);
        document.issues = applied.issues;
        document.suppressed = applied.suppressed;
        Ok(Checked { document, warnings })
    }
}

/// One warning for each pattern that gave up in a document, at the first
/// block where it did.
fn exhausted_warnings(
    rules: &RuleSet,
    document: &Document,
    exhausted: &[Exhausted],
) -> Vec<Warning> {
    if exhausted.is_empty() {
        return Vec::new();
    }
    // Each pattern's first block, and how many more.
    let mut patterns: Vec<(&Exhausted, usize)> = Vec::new();
    for e in exhausted {
        match patterns
            .iter_mut()
            .find(|(p, _)| (p.rule, p.entry, p.tag) == (e.rule, e.entry, e.tag))
        {
            Some((first, more)) => {
                *more += 1;
                if e.at < first.at {
                    *first = e;
                }
            }
            None => patterns.push((e, 0)),
        }
    }
    let mut warnings = Vec::with_capacity(patterns.len());
    for (e, more) in patterns {
        let Some(rule) = rules.get(e.rule) else {
            continue;
        };
        let Some(pattern) = rule.pattern(e.entry, e.tag) else {
            continue;
        };
        warnings.push(Warning {
            display: document.display.clone(),
            rule: rule.id.clone(),
            pattern: pattern.into_owned(),
            position: document.index().position(&document.source, e.at),
            others: more,
        });
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{self, Layer, LayerKind};
    use crate::ctx::Ctx;
    use crate::ignores::Ignores;
    use crate::rules::{self, RuleSource};

    fn config(text: &str) -> Result<Config> {
        let layer = Layer {
            kind: LayerKind::Project,
            base: "/p".into(),
            within: Some("/p".into()),
            origin: "config.toml".into(),
            group: 0,
            file: config::parse(text).unwrap(),
        };
        let ctx = Ctx::new("/p".into(), Some("/home/me".into()), None, false);
        config::merge(&ctx, vec![layer])
    }

    /// The built-in rules, and `mine/slow`, a pattern that backtracks too
    /// much on a run of `a`s.
    fn rules() -> RuleSet {
        let mut sources: Vec<RuleSource<'static>> = rules::builtin().collect();
        sources.push(RuleSource::new(
            "mine/slow",
            "schema = 1\nmessage = \"Slow.\"\npatterns = ['(a|aa)+\\1b']\n",
        ));
        let compiled = RuleSet::compile(sources);
        assert!(compiled.errors.is_empty(), "{:?}", compiled.errors);
        compiled.rules
    }

    fn check(config: &Config, settings: &RunSettings, source: &str) -> Result<Checked> {
        let rules = rules();
        let policy = Policy::try_new(config, &rules, Ignores::default())?;
        Checker::new(&rules, &policy, settings).check(
            "doc.md".into(),
            Some("/p/doc.md".into()),
            Format::Markdown,
            source.into(),
        )
    }

    #[test]
    fn settings_come_from_config() {
        let config = config(
            "schema = 1\nmask = ['x+']\n[check]\nquoted-text = true\nfront-matter = [\"title\"]",
        )
        .unwrap();
        let settings = RunSettings::try_new(&config).unwrap();
        assert!(settings.quoted_text);
        assert!(!settings.code_blocks);
        assert_eq!(settings.front_matter, ["title"]);
        assert!(settings.only.is_none());
        assert!(!settings.keep_suppressed);

        // Loading config checks its patterns, but a caller can make one.
        let mut config = Config::default();
        config.mask.push(config::Sourced {
            value: "(".into(),
            origin: "config.toml".into(),
        });
        let e = RunSettings::try_new(&config).unwrap_err();
        assert!(matches!(e, Error::Usage(_)), "{e}");
    }

    #[test]
    fn only_keeps_the_given_rules_issues_patterns_and_hidden_issues() {
        let config = config("schema = 1\naccept = [\"synergy\"]").unwrap();
        let a = "a".repeat(40);
        let source = format!("We utilize synergy.\n\n{a}\n");
        let rules = rules();
        let mut settings = RunSettings::try_new(&config).unwrap();
        settings.keep_suppressed = true;
        let all = check(&config, &settings, &source).unwrap();
        assert_eq!(all.warnings.len(), 1);
        let hidden: HashSet<RuleIndex> = all
            .document
            .suppressed
            .iter()
            .map(|s| s.issue.rule)
            .collect();
        let utilize = all
            .document
            .issues
            .iter()
            .find(|i| i.matched == "utilize")
            .unwrap()
            .rule;
        assert!(!hidden.is_empty() && !hidden.contains(&utilize));

        // Each issue, pattern that gave up, and hidden issue is of a rule
        // `only` keeps.
        let only = |settings: &RunSettings| -> Checked {
            let keep = settings.only.as_ref().unwrap();
            let checked = check(&config, settings, &source).unwrap();
            let rules = checked.document.issues.iter().map(|i| i.rule);
            let hidden = checked.document.suppressed.iter().map(|s| s.issue.rule);
            assert!(rules.chain(hidden).all(|r| keep.contains(&r)));
            checked
        };
        settings.only = Some([utilize].into());
        let some = only(&settings);
        assert!(!some.document.issues.is_empty());
        assert!(some.warnings.is_empty());
        assert!(some.document.suppressed.is_empty());

        let slow = rules
            .rules()
            .iter()
            .find(|r| r.id == "mine/slow")
            .unwrap()
            .index;
        let mut keep = hidden;
        keep.insert(slow);
        settings.only = Some(keep);
        let others = only(&settings);
        assert!(others.document.issues.iter().all(|i| i.rule != utilize));
        assert_eq!(others.warnings.len(), 1);
        assert_eq!(
            others.document.suppressed.len(),
            all.document.suppressed.len()
        );
    }

    #[test]
    fn a_bad_directive_is_an_error_where_it_is() {
        let config = config("schema = 1").unwrap();
        let settings = RunSettings::try_new(&config).unwrap();
        let source = "Fine.\n\n  <!-- proserunner-disable default/jargn -->\n";
        let e = check(&config, &settings, source).unwrap_err();
        match e {
            Error::Control { origin, message } => {
                assert_eq!(origin, "doc.md:3:28");
                assert!(message.contains("default/jargon"), "{message}");
            }
            e => panic!("not a control error: {e}"),
        }
    }

    #[test]
    fn a_pattern_that_gives_up_warns_once() {
        let config = config("schema = 1").unwrap();
        let settings = RunSettings::try_new(&config).unwrap();
        let a = "a".repeat(40);
        let source = format!("We utilize it.\n\n{a}\n\n{a}\n");
        let checked = check(&config, &settings, &source).unwrap();
        assert_eq!(
            checked.warnings,
            [Warning {
                display: "doc.md".into(),
                rule: "mine/slow".into(),
                pattern: "(a|aa)+\\1b".into(),
                position: Position { line: 3, column: 1 },
                others: 1,
            }]
        );
    }
}
