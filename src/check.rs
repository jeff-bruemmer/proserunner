//! Checks one document: scan, lint and policy, from source text to a
//! [`Document`]. Pure.
//!
//! The binary, editors and tests check text the same way: make
//! [`RunSettings`] from config, change what a command line changes, and
//! give each [`Source`] to a [`Checker`].

use std::borrow::Cow;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::lint::{self, Exhausted, Linted};
use crate::policy::{Keep, Policy};
use crate::report::{Document, Position};
use crate::rules::RuleSet;
use crate::scan::{self, Mask, Options, Problem, Scanned};
use crate::source::Source;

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
    pub front_matter: Vec<Cow<'static, str>>,
    /// Which rules' issues are kept, and whether [`Document::suppressed`]
    /// holds the issues the policy hid. The default keeps every rule's,
    /// and no hidden ones.
    pub keep: Keep,
}

impl RunSettings {
    /// Config's settings. A `mask` pattern that doesn't compile is an
    /// error.
    pub fn try_new(config: &Config) -> Result<RunSettings> {
        let mask = Mask::try_new(config.mask.iter().map(|m| &m.value))
            .map_err(|m| Error::Usage(m.into()))?;
        Ok(RunSettings {
            quoted_text: config.quoted_text.value,
            code_blocks: config.code_blocks.value,
            mask,
            front_matter: config.front_matter.value.clone(),
            keep: Keep::default(),
        })
    }

    /// These settings, as a scan takes them.
    fn scan_options(&self) -> Options<'_> {
        Options {
            quoted_text: self.quoted_text,
            code_blocks: self.code_blocks,
            mask: Some(&self.mask),
            front_matter: &self.front_matter,
        }
    }
}

/// Checks documents with one rule set, policy and settings.
#[derive(Debug)]
pub struct Checker<'run> {
    rules: &'run RuleSet,
    policy: &'run Policy,
    settings: &'run RunSettings,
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
    /// when [`Keep::suppressed`] is on.
    pub document: Document,
    /// One for each pattern that gave up.
    pub warnings: Vec<Warning>,
    /// Set when it was read as another format. A document that wasn't read
    /// is an [`Error::Unread`] instead.
    pub problem: Option<Problem>,
}

impl<'run> Checker<'run> {
    /// A checker. A `policy` made for other rules than `rules` is an
    /// [`Error::Mismatched`]: it would read their issues as other rules'.
    /// [`Workspace::checker`](crate::workspace::Workspace::checker) pairs
    /// the two itself.
    pub fn try_new(
        rules: &'run RuleSet,
        policy: &'run Policy,
        settings: &'run RunSettings,
    ) -> Result<Self> {
        if policy.is_for(rules) {
            Ok(Checker::paired(rules, policy, settings))
        } else {
            Err(Error::Mismatched)
        }
    }

    /// A checker whose `policy` the caller made for `rules`.
    pub(crate) fn paired(
        rules: &'run RuleSet,
        policy: &'run Policy,
        settings: &'run RunSettings,
    ) -> Self {
        Checker {
            rules,
            policy,
            settings,
        }
    }

    /// Scans, lints and applies the policy to one document. A document
    /// that its parser can't read is an [`Error::Unread`], and an inline
    /// control comment that names an unknown rule is an
    /// [`Error::Control`] at `display:line:col`.
    pub fn check(&self, source: Source) -> Result<Checked> {
        let linted = lint::document(
            self.rules,
            source.format,
            &source.text,
            self.settings.scan_options(),
        );
        self.decide(source, linted)
    }

    /// Like [`Checker::check`], for a document the caller scanned, such as
    /// one in a format proserunner doesn't read. `scanned` holds what
    /// [`ViewBuilder`](crate::scan::ViewBuilder) built from `source`'s
    /// text. URLs, quoted text and `mask` are hidden here; which code
    /// blocks and front matter to read is up to the caller.
    /// `source.format` isn't used.
    ///
    /// ```
    /// use proserunner::check::{Checker, RunSettings};
    /// use proserunner::config::Config;
    /// use proserunner::ignores::Ignores;
    /// use proserunner::policy::Policy;
    /// use proserunner::rules::{self, RuleSet};
    /// use proserunner::scan::{Directive, Format, Scanned, Scope, ViewBuilder};
    /// use proserunner::source::Source;
    ///
    /// /// Subtitles: a `NOTE` line is a comment, and one with an arrow a time.
    /// fn scan(source: &str) -> Scanned {
    ///     let (mut blocks, mut directives) = (Vec::new(), Vec::new());
    ///     let mut at = 0;
    ///     for line in source.split_inclusive('\n') {
    ///         if let Some(comment) = line.strip_prefix("NOTE") {
    ///             let start = at + "NOTE".len();
    ///             directives.extend(Directive::parse(comment, start, at + line.len()));
    ///         } else if !line.contains("-->") {
    ///             let mut view = ViewBuilder::new(Scope::Paragraph, None);
    ///             view.push_source(line, at);
    ///             blocks.extend(view.finish());
    ///         }
    ///         at += line.len();
    ///     }
    ///     Scanned::new(blocks, directives)
    /// }
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let rules = RuleSet::compile(rules::builtin()).rules;
    /// let config = Config::default();
    /// let policy = Policy::try_new(&config, &rules, Ignores::default())?;
    /// let settings = RunSettings::try_new(&config)?;
    /// let checker = Checker::try_new(&rules, &policy, &settings)?;
    ///
    /// let text = "00:01 --> 00:02\nWe utilize it.\nNOTE proserunner-disable\nWe utilize it.\n";
    /// let source = Source::new("a.vtt", None, Format::Text, text);
    /// let checked = checker.check_scanned(source, scan(text))?;
    /// let found: Vec<&str> = checked.document.issues.iter().map(|i| &text[i.span.clone()]).collect();
    /// assert_eq!(found, ["utilize"]);
    /// # Ok(())
    /// # }
    /// ```
    pub fn check_scanned(&self, source: Source, mut scanned: Scanned) -> Result<Checked> {
        scan::hide(&mut scanned, self.settings.scan_options());
        let linted = lint::scanned(self.rules, &source.text, scanned);
        self.decide(source, linted)
    }

    /// Applies the policy to what was found in `source`.
    fn decide(&self, source: Source, mut linted: Linted) -> Result<Checked> {
        let problem = linted.problem.take();
        if let Some(Problem::Unread { why }) = problem {
            return Err(Error::Unread {
                origin: source.display,
                why,
            });
        }
        let mut document = Document::new(source, Vec::new());
        let applied = self
            .policy
            .apply(
                document.source.path.as_deref(),
                &document.source.text,
                linted,
                document.index(),
                &self.settings.keep,
            )
            .map_err(|e| {
                let at = document.index().position(&document.source.text, e.at);
                Error::Control {
                    origin: format!("{}:{}:{}", document.source.display, at.line, at.column),
                    message: e.message,
                }
            })?;
        let warnings = exhausted_warnings(self.rules, &document, &applied.exhausted);
        document.issues = applied.issues;
        document.suppressed = applied.suppressed;
        Ok(Checked {
            document,
            warnings,
            problem,
        })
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
            display: document.source.display.clone(),
            rule: rule.id.clone(),
            pattern: pattern.into_owned(),
            position: document.index().position(&document.source.text, e.at),
            others: more,
        });
    }
    warnings
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::config;
    use crate::ctx::Ctx;
    use crate::ignores::Ignores;
    use crate::rules::{self, RuleIndex, RuleSource};
    use crate::scan::Format;

    fn config(text: &str) -> Result<Config> {
        let ctx = Ctx::new("/p".into(), Some("/home/me".into()), None, false);
        config::from_texts(&ctx, &[("/p", "config.toml", text)])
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

    #[test]
    fn a_policy_for_other_rules_is_an_error() {
        let config = Config::default();
        let settings = RunSettings::try_new(&config).unwrap();
        let builtin = RuleSet::compile(rules::builtin()).rules;
        let policy = Policy::try_new(&config, &builtin, Ignores::default()).unwrap();
        assert!(Checker::try_new(&builtin, &policy, &settings).is_ok());
        let others = rules();
        let mismatched = Checker::try_new(&others, &policy, &settings);
        assert!(matches!(mismatched, Err(Error::Mismatched)));
    }

    fn check(config: &Config, settings: &RunSettings, source: &str) -> Result<Checked> {
        let rules = rules();
        let policy = Policy::try_new(config, &rules, Ignores::default())?;
        Checker::try_new(&rules, &policy, settings)?.check(Source::new(
            "doc.md",
            Some("/p/doc.md".into()),
            Format::Markdown,
            source,
        ))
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
        assert!(settings.keep.only.is_none());
        assert!(!settings.keep.suppressed);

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
        settings.keep.suppressed = true;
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
            let keep = settings.keep.only.as_ref().unwrap();
            let checked = check(&config, settings, &source).unwrap();
            let rules = checked.document.issues.iter().map(|i| i.rule);
            let hidden = checked.document.suppressed.iter().map(|s| s.issue.rule);
            assert!(rules.chain(hidden).all(|r| keep.contains(&r)));
            checked
        };
        settings.keep.only = Some([utilize].into());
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
        settings.keep.only = Some(keep);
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
