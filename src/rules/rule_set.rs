//! Turns rule files into a [`RuleSet`]: validated rules plus one shared
//! matcher for all of them.
//!
//! Literal `words` from every rule go into one table;
//! `patterns` go into one `RegexSet`. Linting a block is then
//! about one scan of its text, however many rules there are.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt::{self, Debug, Formatter};

use regex::{Regex, RegexSet, RegexSetBuilder};

use super::checks::{self, Check, Want};
use super::expand;
use super::literals::{Literal, Literals};
use super::relaxed;
use super::rule::{CompiledCheck, CompiledEntry, EntryKind, EntryRef, Exception, Rule, Wording};
use super::rule_file::{self, Case, Entry, Except, Level, RuleFile, SCHEMA, Term};
use super::rule_source::RuleSource;
use super::template::{COMMON, Template};
use crate::english;
use crate::error::Error;
use crate::prose;
use crate::scan::Scope;
use crate::settings::{self, Problems};
use crate::typo;

/// Backtracking budget for patterns that need lookaround or backreferences.
const BACKTRACK_LIMIT: usize = 100_000;

/// How large the shared `RegexSet` may grow: regex's own default.
const SET_SIZE_LIMIT: usize = 10 * (1 << 20);

/// Default message for entries that suggest replacements.
const SUGGEST_MESSAGE: &str = "Prefer: {suggestion}.";

/// A rule's place in the [`RuleSet`] that compiled it. Another set reads
/// it as one of its own rules, or as none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RuleIndex(u32);

impl RuleIndex {
    pub(crate) fn new(index: usize) -> Self {
        RuleIndex(index32(index))
    }

    /// For tables of the caller's own, one entry per rule.
    pub const fn as_usize(self) -> usize {
        self.0 as usize
    }
}

/// `index` as the `u32` that rules, entries, checks and blocks are counted
/// in. One past what that holds is the largest, which is no one's index, so
/// it reads as none and never as another's.
pub(crate) fn index32(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

/// What [`RuleSet::compile`] made of its sources.
#[derive(Debug)]
#[non_exhaustive]
#[must_use = "rule files that failed are in `errors`"]
pub struct Compiled {
    /// Every rule that compiled.
    pub rules: RuleSet,
    /// One per rule file left out, with each of its problems (see
    /// [`Error::each`]).
    pub errors: Vec<Error>,
    /// Problems that don't stop any rule from loading, such as patterns
    /// running slower than they could.
    pub warnings: Vec<String>,
}

/// Which rule entry a matcher pattern belongs to, or which check wants
/// it, whether a match must sit on word boundaries, and whether its
/// issues need the pattern's groups.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Target {
    pub rule: RuleIndex,
    pub entry: EntryRef,
    /// For a check, which of its wants; 0 for an entry.
    pub tag: u32,
    pub left: bool,
    pub right: bool,
    pub captures: bool,
}

/// A regex and the target its matches go to.
pub(crate) struct Targeted<R> {
    pub target: Target,
    pub regex: R,
    /// The group each placeholder reads, in [`capture_slots`] order, when
    /// the target needs the groups.
    pub groups: Vec<usize>,
}

/// A backtracking regex, and a cheap test for blocks it can't match.
pub(crate) struct Backtracking {
    pub member: Targeted<fancy_regex::Regex>,
    /// It matches only in blocks this does. `None` runs it on every block.
    pub filter: Option<Regex>,
}

#[derive(Default)]
pub(crate) struct Matcher {
    pub literals: Literals,
    /// Which of `set_members` can match a block. `None` runs them all:
    /// there are too few to filter, or together they were too large for
    /// one set.
    pub set: Option<RegexSet>,
    pub set_members: Vec<Targeted<Regex>>,
    pub fancy: Vec<Backtracking>,
    /// The rules that have checks.
    pub checked: Vec<RuleIndex>,
}

/// Compiled rules and one shared matcher for all of them.
pub struct RuleSet {
    pub(crate) rules: Vec<Rule>,
    pub(crate) matcher: Matcher,
    /// The ids of rule files that didn't compile, so config that names
    /// one isn't taken for a typo.
    pub(crate) left_out: Vec<String>,
}

impl Debug for RuleSet {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.rules.iter().map(|r| &r.id))
            .finish()
    }
}

impl RuleSet {
    /// Compiles every source. A broken rule file is returned as an error and
    /// left out; the rest still compile.
    pub fn compile<'text>(sources: impl IntoIterator<Item = RuleSource<'text>>) -> Compiled {
        Self::compile_with(sources, SET_SIZE_LIMIT)
    }

    /// [`compile`](Self::compile), with the shared `RegexSet` limited to
    /// `set_limit` bytes.
    pub(crate) fn compile_with<'text>(
        sources: impl IntoIterator<Item = RuleSource<'text>>,
        set_limit: usize,
    ) -> Compiled {
        let mut rules: Vec<Rule> = Vec::new();
        let mut errors = Vec::new();
        let mut left_out = Vec::new();
        let mut parts = Parts::default();

        for source in sources {
            if rules.iter().any(|r| r.id == source.id) {
                errors.push(Error::rule(
                    source.origin,
                    format!("another rule already has the id `{}`", source.id),
                ));
                continue;
            }
            match compile_rule(&source, RuleIndex::new(rules.len())) {
                Ok((rule, rule_parts)) => {
                    rules.push(rule);
                    parts.append(rule_parts);
                }
                Err(problems) => {
                    let each = problems
                        .into_iter()
                        .map(|p| Error::rule(&source.origin, p))
                        .collect();
                    errors.extend(Error::all(each).err());
                    left_out.push(source.id);
                }
            }
        }

        let mut warnings = Vec::new();
        let set = match parts.regex_set(set_limit) {
            Ok(set) => set,
            // Each regex compiled alone, so only their combined size fails.
            Err(_) => {
                warnings.push(unfiltered_warning(&rules, &parts.regexes));
                None
            }
        };
        let rules = match parts.build(set) {
            Ok(matcher) => RuleSet {
                rules,
                matcher,
                left_out,
            },
            Err(message) => {
                errors.push(Error::rule("rules", message));
                left_out.extend(rules.into_iter().map(|r| r.id));
                RuleSet {
                    rules: Vec::new(),
                    matcher: Matcher::default(),
                    left_out,
                }
            }
        };
        Compiled {
            rules,
            errors,
            warnings,
        }
    }

    /// Every rule, in index order.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// The rule at `index`, or `None` if this set has none there.
    pub fn get(&self, index: RuleIndex) -> Option<&Rule> {
        self.rules.get(index.as_usize())
    }

    /// How many rules it holds.
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// True when it holds no rules.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The rule a person means by `query`: its id, or its name alone
    /// (`hedging` for `default/hedging`) when only one rule has that name.
    /// The error says why nothing matched.
    pub fn find(&self, query: &str) -> Result<&Rule, FindError> {
        if let Some(rule) = self.rules.iter().find(|r| r.id == query) {
            return Ok(rule);
        }
        let named: Vec<&Rule> = self
            .rules
            .iter()
            .filter(|r| id_name(&r.id) == query)
            .collect();
        match named.as_slice() {
            [rule] => Ok(rule),
            [] => {
                let ids = || self.rules.iter().map(|r| r.id.as_str());
                // A name alone is compared with names, an id with ids.
                let hint = if query.contains('/') {
                    typo::closest(query, ids())
                } else {
                    typo::closest(query, ids().map(id_name))
                        .and_then(|name| ids().find(|id| id_name(id) == name))
                };
                Err(FindError::NoRule {
                    query: query.to_owned(),
                    closest: hint.map(str::to_owned),
                })
            }
            several => Err(FindError::Several {
                name: query.to_owned(),
                ids: several.iter().map(|r| r.id.clone()).collect(),
            }),
        }
    }

    /// The rules from `source`, as `source/*` means them. None is an
    /// error, with the closest source.
    pub fn find_source(&self, source: &str) -> Result<Vec<&Rule>, FindError> {
        let from: Vec<&Rule> = self
            .rules
            .iter()
            .filter(|r| id_source(&r.id) == source)
            .collect();
        if !from.is_empty() {
            return Ok(from);
        }
        let sources = self.rules.iter().map(|r| id_source(&r.id));
        Err(FindError::NoSource {
            name: source.to_owned(),
            closest: typo::closest_within(source, sources, 2).map(str::to_owned),
        })
    }
}

/// Why [`RuleSet::find`] or [`RuleSet::find_source`] found no rule.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FindError {
    /// No rule has the id or the name.
    #[error("no rule has the id `{query}`{}", hint(closest.as_deref(), ""))]
    NoRule {
        /// What was asked for.
        query: String,
        /// The id of the rule it most likely means.
        closest: Option<String>,
    },
    /// Several rules have the name, so only an id says which.
    #[error("several rules are named `{name}`: {}", backticked(ids))]
    Several {
        /// The name they share.
        name: String,
        /// Their ids.
        ids: Vec<String>,
    },
    /// No rules come from the source.
    #[error("no rules come from `{name}`{}", hint(closest.as_deref(), "/*"))]
    NoSource {
        /// The source asked for.
        name: String,
        /// The source it most likely means.
        closest: Option<String>,
    },
}

/// " (did you mean …?)" for the `closest` thing to what was asked for,
/// with `suffix` after it.
fn hint(closest: Option<&str>, suffix: &str) -> String {
    closest
        .map(|c| format!(" (did you mean `{c}{suffix}`?)"))
        .unwrap_or_default()
}

/// `ids`, each in backticks, with commas between.
fn backticked(ids: &[String]) -> String {
    let quoted: Vec<String> = ids.iter().map(|id| format!("`{id}`")).collect();
    quoted.join(", ")
}

/// The source part of a rule id: `default` for `default/hedging`.
pub(crate) fn id_source(id: &str) -> &str {
    id.split_once('/').map_or(id, |(source, _)| source)
}

/// The name part of a rule id: `hedging` for `default/hedging`.
pub(crate) fn id_name(id: &str) -> &str {
    id.rsplit_once('/').map_or(id, |(_, name)| name)
}

/// Matcher inputs collected from every rule before building.
#[derive(Default)]
struct Parts {
    literals: Vec<Literal>,
    regexes: Vec<Targeted<Regex>>,
    fancy: Vec<Backtracking>,
    checked: Vec<RuleIndex>,
}

impl Parts {
    /// Adds one piece for `target`.
    fn push(&mut self, matcher: PieceMatcher, target: Target, case: Case) {
        match matcher {
            PieceMatcher::Literal(text) => self.literals.push(Literal { text, case, target }),
            PieceMatcher::Regex(regex) => {
                let groups = groups(target, regex.capture_names());
                self.regexes.push(Targeted {
                    target,
                    regex,
                    groups,
                });
            }
            PieceMatcher::Fancy(regex) => {
                let groups = groups(target, regex.capture_names());
                let filter = relaxed::relaxed(regex.as_str());
                let member = Targeted {
                    target,
                    regex,
                    groups,
                };
                self.fancy.push(Backtracking { member, filter });
            }
        }
    }

    fn append(&mut self, mut other: Parts) {
        self.literals.append(&mut other.literals);
        self.regexes.append(&mut other.regexes);
        self.fancy.append(&mut other.fancy);
        self.checked.append(&mut other.checked);
    }

    /// One set for every linear regex, so each runs only in blocks it can
    /// match. `None` when there are too few for that to save anything.
    fn regex_set(&self, limit: usize) -> Result<Option<RegexSet>, regex::Error> {
        if self.regexes.len() < 2 {
            return Ok(None);
        }
        RegexSetBuilder::new(self.regexes.iter().map(|t| t.regex.as_str()))
            .size_limit(limit)
            .build()
            .map(Some)
    }

    fn build(self, set: Option<RegexSet>) -> Result<Matcher, String> {
        Ok(Matcher {
            literals: Literals::try_new(self.literals)?,
            set,
            set_members: self.regexes,
            fancy: self.fancy,
            checked: self.checked,
        })
    }
}

/// Why every regex runs on every block: together they're too large for
/// one set. Names the rule with the most, the likeliest to split or trim.
fn unfiltered_warning(rules: &[Rule], regexes: &[Targeted<Regex>]) -> String {
    let mut counts: HashMap<RuleIndex, usize> = HashMap::new();
    for t in regexes {
        *counts.entry(t.target.rule).or_default() += 1;
    }
    let most = counts
        .into_iter()
        .max_by_key(|&(rule, n)| (n, Reverse(rule)))
        .and_then(|(rule, n)| Some((rules.get(rule.as_usize())?, n)));
    let culprit = most
        .map(|(rule, n)| format!("; `{}` has the most ({n})", rule.id))
        .unwrap_or_default();
    format!(
        "the rules' patterns are too large to filter together, so each one runs on every block, which is slower{culprit}"
    )
}

/// [`Template::parse`], with its mistake as a problem of this rule file.
fn message_template(s: &str, vars: &[&str]) -> Result<Template, String> {
    Template::parse(s, vars).map_err(String::from)
}

/// [`Template::suggestion`], with its mistake as a problem of this rule
/// file.
fn suggestion_template(s: &str, vars: &[&str]) -> Result<Template, String> {
    Template::suggestion(s, vars).map_err(String::from)
}

/// A display name from a file stem: `needless-variants` → `Needless variants`.
fn name_from_stem(stem: &str) -> String {
    english::capitalized(&stem.replace(['-', '_'], " "))
}

/// One rule, and what it adds to the shared matcher, or every problem
/// that keeps it from compiling. `index` is the rule's place in the set.
/// A TOML mistake stops at the first, since nothing after it is read.
fn compile_rule(source: &RuleSource<'_>, index: RuleIndex) -> Result<(Rule, Parts), Vec<String>> {
    let file: RuleFile = rule_file::parse(&source.text).map_err(|e| vec![e])?;
    settings::check_schema(file.schema, SCHEMA).map_err(|e| vec![e])?;
    let mut problems = Problems::default();
    let checks = problems.keep(checks::compile(&file)).unwrap_or_default();
    if file.words.is_empty()
        && file.patterns.is_empty()
        && file.terms.is_empty()
        && checks.is_empty()
        && problems.is_empty()
    {
        let keys: Vec<String> = checks::keys().map(|k| format!("`{k}`")).collect();
        problems.add(format!(
            "the rule has nothing to match: add `words`, `patterns`, `terms`, or a check ({})",
            keys.join(", ")
        ));
    }
    if !file.heading_levels.is_empty()
        && !file.scope.is_empty()
        && !file.scope.contains(&Scope::Heading)
    {
        problems.add(
            "`heading-levels` chooses headings, but `scope` has no \"heading\": add it, or drop `heading-levels`"
                .into(),
        );
    }

    let RuleFile {
        name,
        message,
        level,
        explain,
        case,
        scope,
        heading_levels,
        except,
        words,
        patterns,
        terms,
        examples,
        ..
    } = file;
    let mut rule_message = RuleMessage::new(message.as_deref());
    let mut entries = Vec::new();
    let mut parts = Parts::default();
    let drafts = words
        .into_iter()
        .map(|e| Ok(Draft::entry(EntryKind::Word, e, case, level)))
        .chain(
            patterns
                .into_iter()
                .map(|e| Ok(Draft::entry(EntryKind::Pattern, e, case, level))),
        )
        .chain(terms.into_iter().map(|t| Draft::term(t, level)));
    for draft in drafts {
        let Some(draft) = problems.keep(draft) else {
            continue;
        };
        let Some(pieces) = problems.keep(pieces(
            draft.kind,
            &draft.source,
            &draft.variants,
            draft.case,
        )) else {
            continue;
        };
        let groups = match (draft.kind, pieces.first()) {
            (EntryKind::Pattern, Some(piece)) => group_vars(&draft.source, &piece.matcher),
            _ => Ok(Vec::new()),
        };
        let Some(groups) = problems.keep(groups) else {
            continue;
        };
        let vars: Vec<&str> = groups.iter().map(String::as_str).collect();
        let Some(wording) = problems.keep(draft.wording(&vars, &mut rule_message)) else {
            continue;
        };
        let captures =
            wording.message.uses_vars() || wording.suggest.iter().any(Template::uses_vars);
        for piece in pieces {
            let target = Target {
                rule: index,
                entry: EntryRef::Entry(index32(entries.len())),
                tag: 0,
                left: piece.left,
                right: piece.right,
                captures,
            };
            parts.push(piece.matcher, target, draft.case);
        }
        entries.push(CompiledEntry {
            source: draft.source,
            variants: draft.variants,
            kind: draft.kind,
            case: draft.case,
            level: draft.level,
            wording,
        });
    }

    for (i, check) in checks.iter().enumerate() {
        problems.keep(add_wants(&mut parts, check, index, index32(i)));
    }
    let checks: Vec<CompiledCheck> = checks
        .into_iter()
        .filter_map(|check| {
            let wording = problems.keep(check_wording(&check, message.as_deref()))?;
            Some(CompiledCheck { check, wording })
        })
        .collect();
    if checks.is_empty() {
        problems.keep(rule_message.check_unused());
    } else {
        parts.checked.push(index);
    }

    let except: Vec<Exception> = except
        .iter()
        .filter_map(|e| problems.keep(exception(e, case)))
        .collect();
    if !problems.is_empty() {
        return Err(problems.into_vec());
    }

    let stem = id_name(&source.id);
    let rule = Rule {
        index,
        id: source.id.clone(),
        name: name.unwrap_or_else(|| name_from_stem(stem)),
        origin: source.origin.clone(),
        level,
        explain,
        case,
        scope,
        heading_levels,
        except,
        entries,
        checks,
        examples,
    };
    Ok((rule, parts))
}

/// An entry from `words`, `patterns` or `terms`, with the rule's settings
/// filled in where it has none of its own.
struct Draft {
    kind: EntryKind,
    /// The word or pattern, or the term normalized.
    source: String,
    variants: Vec<String>,
    case: Case,
    level: Level,
    message: Option<String>,
    suggest: Vec<String>,
}

impl Draft {
    /// An entry, with the rule's `case` and `level` where it has none.
    fn entry(kind: EntryKind, e: Entry, case: Case, level: Level) -> Draft {
        Draft {
            kind,
            source: e.pattern,
            variants: Vec::new(),
            case: e.case.unwrap_or(case),
            level: e.level.unwrap_or(level),
            message: e.message,
            suggest: e.suggest,
        }
    }

    /// A term matches any case, and suggests itself.
    fn term(t: Term, level: Level) -> Result<Draft, String> {
        let term = prose::normalize(&t.term);
        if term.is_empty() {
            return Err("terms can't be empty".into());
        }
        Ok(Draft {
            kind: EntryKind::Term,
            source: term,
            variants: t.variants,
            case: Case::Insensitive,
            level: t.level.unwrap_or(level),
            message: t.message,
            suggest: Vec::new(),
        })
    }

    /// Its message and suggestions, whose placeholders are the common ones
    /// and then `vars`, a pattern's groups. Errors name the entry.
    fn wording(&self, vars: &[&str], rule_message: &mut RuleMessage) -> Result<Wording, String> {
        let at = |e: String| format!("`{}`: {e}", self.source);
        let suggest = match self.kind {
            EntryKind::Term => vec![Template::literal(&self.source)],
            _ => self
                .suggest
                .iter()
                .map(|s| {
                    if s.trim().is_empty() {
                        return Err("suggestions can't be empty".to_owned());
                    }
                    suggestion_template(s, vars)
                })
                .collect::<Result<_, _>>()
                .map_err(at)?,
        };
        // A mistake in the rule's message is the same for every entry
        // without groups, so it names none of them, and shows once.
        let in_rule_message = |e: String| if vars.is_empty() { e } else { at(e) };
        let message = match self.message.as_deref() {
            Some(m) => message_template(m, vars).map_err(at)?,
            None => match rule_message.parse(vars).map_err(in_rule_message)? {
                Some(t) => t,
                None if !suggest.is_empty() => message_template(SUGGEST_MESSAGE, &[])?,
                None => {
                    return Err(format!(
                        "`{}` has no message: add `message` to the rule or to this entry",
                        self.source
                    ));
                }
            },
        };
        if message.uses_suggestion() && suggest.is_empty() {
            return Err(at(
                "the message uses {suggestion}, but the entry has no `suggest`".into(),
            ));
        }
        Ok(Wording { message, suggest })
    }
}

/// The rule's `message`, parsed once for every entry without groups, and
/// again for each that has some.
struct RuleMessage<'file> {
    written: Option<&'file str>,
    common: Option<Result<Template, String>>,
    /// Whether an entry used it, so it was checked.
    used: bool,
}

impl<'file> RuleMessage<'file> {
    fn new(written: Option<&'file str>) -> Self {
        RuleMessage {
            written,
            common: None,
            used: false,
        }
    }

    /// The message with placeholders `vars`, or `None` when the rule has
    /// none.
    fn parse(&mut self, vars: &[&str]) -> Result<Option<Template>, String> {
        let Some(m) = self.written else {
            return Ok(None);
        };
        self.used = true;
        if vars.is_empty() {
            let common = self.common.get_or_insert_with(|| message_template(m, &[]));
            return common.clone().map(Some);
        }
        message_template(m, vars).map(Some)
    }

    /// A message no entry or check used is still checked, so a mistake in
    /// it is never silent.
    fn check_unused(&mut self) -> Result<(), String> {
        if !self.used {
            self.parse(&[])?;
        }
        Ok(())
    }
}

/// The placeholders a pattern's groups fill. A group can't take the name
/// of a common placeholder.
fn group_vars(pattern: &str, matcher: &PieceMatcher) -> Result<Vec<String>, String> {
    let slots = match matcher {
        PieceMatcher::Regex(r) => capture_slots(r.capture_names()),
        PieceMatcher::Fancy(r) => capture_slots(r.capture_names()),
        PieceMatcher::Literal(_) => Vec::new(),
    };
    slots
        .into_iter()
        .map(|Slot { name, .. }| {
            if COMMON.contains(&name.as_ref()) {
                return Err(format!(
                    "`{pattern}`: a group can't be named `{name}`, since every message has {{{name}}}"
                ));
            }
            Ok(name.into_owned())
        })
        .collect()
}

/// A placeholder a pattern's groups fill, and the group it reads.
struct Slot<'regex> {
    name: Cow<'regex, str>,
    group: usize,
}

/// The groups a match reads for `target`'s placeholders, once, so
/// matching doesn't work them out again in every block.
fn groups<'a>(target: Target, names: impl Iterator<Item = Option<&'a str>>) -> Vec<usize> {
    if !target.captures {
        return Vec::new();
    }
    capture_slots(names).iter().map(|s| s.group).collect()
}

/// Each placeholder a pattern's groups fill: `{1}` to `{n}`, then each
/// named group by its name.
fn capture_slots<'a>(names: impl Iterator<Item = Option<&'a str>>) -> Vec<Slot<'a>> {
    let names: Vec<Option<&str>> = names.collect();
    let numbered = (1..names.len()).map(|group| Slot {
        name: Cow::Owned(group.to_string()),
        group,
    });
    let named = names.iter().enumerate().filter_map(|(group, n)| {
        Some(Slot {
            name: Cow::Borrowed((*n)?),
            group,
        })
    });
    numbered.chain(named).collect()
}

/// An `except` item, compiled with the rule's case.
fn exception(e: &Except, case: Case) -> Result<Exception, String> {
    match e {
        Except::Text(t) => Ok(Exception::Text(case.fold(&prose::normalize(t)))),
        Except::Pattern(p) => {
            // Parsed alone first, so `a)|(b` can't escape the anchors.
            regex_syntax::parse(p).map_err(|e| format!("invalid except pattern `{p}`: {e}"))?;
            let flags = if case == Case::Insensitive {
                "(?i)"
            } else {
                ""
            };
            let regex = Regex::new(&format!("{flags}^(?:{p})$"))
                .map_err(|e| format!("invalid except pattern `{p}`: {e}"))?;
            Ok(Exception::Pattern {
                source: p.clone(),
                regex,
            })
        }
    }
}

/// Adds what check `check` of rule `rule` wants found to the shared
/// matcher. Its patterns' groups come with each match.
fn add_wants(parts: &mut Parts, check: &Check, rule: RuleIndex, at: u32) -> Result<(), String> {
    let key = check.spec().key;
    for (tag, want) in check.wants().into_iter().enumerate() {
        let (piece, case) = match &want {
            Want::Literal(word, case) => (literal_piece(word, word, *case), *case),
            Want::Pattern(pattern) => (pattern_piece(pattern, Case::Sensitive), Case::Sensitive),
        };
        let piece = piece.map_err(|e| format!("`{key}`: {e}"))?;
        let target = Target {
            rule,
            entry: EntryRef::Check(at),
            tag: index32(tag),
            left: piece.left,
            right: piece.right,
            captures: matches!(want, Want::Pattern(_)),
        };
        parts.push(piece.matcher, target, case);
    }
    Ok(())
}

/// A check's message and suggestions: the rule's message, or the check's
/// own default, with the check's placeholders.
fn check_wording(check: &Check, rule_message: Option<&str>) -> Result<Wording, String> {
    let spec = check.spec();
    let at = |e: String| format!("`{}`: {e}", spec.key);
    let suggest: Vec<Template> = spec
        .suggest
        .iter()
        .map(|s| suggestion_template(s, spec.vars))
        .collect::<Result<_, _>>()
        .map_err(at)?;
    let message = message_template(rule_message.unwrap_or(spec.message), spec.vars).map_err(at)?;
    if message.uses_suggestion() && suggest.is_empty() {
        return Err(format!(
            "`{}` has no suggestions, so its message can't use {{suggestion}}",
            spec.key
        ));
    }
    Ok(Wording { message, suggest })
}

/// One thing an entry matches: a `words` entry has one per brace
/// expansion; a term one per spelling; a pattern has one.
pub(super) struct Piece {
    pub matcher: PieceMatcher,
    pub left: bool,
    pub right: bool,
}

pub(super) enum PieceMatcher {
    /// Normalized; found by the shared table of words.
    Literal(String),
    Regex(Regex),
    Fancy(fancy_regex::Regex),
}

/// What an entry compiles to. The compiler and `explain` both use this,
/// so what `explain` shows is what runs. `variants` are a term's other
/// spellings.
pub(super) fn pieces(
    kind: EntryKind,
    source: &str,
    variants: &[String],
    case: Case,
) -> Result<Vec<Piece>, String> {
    match kind {
        EntryKind::Word => word_pieces(source, case),
        EntryKind::Pattern => Ok(vec![pattern_piece(source, case)?]),
        EntryKind::Term => {
            let mut out = vec![literal_piece(source, source, case)?];
            for v in variants {
                out.extend(word_pieces(v, case)?);
            }
            Ok(out)
        }
    }
}

fn word_pieces(pattern: &str, case: Case) -> Result<Vec<Piece>, String> {
    expand::expand(pattern)?
        .iter()
        .map(|word| literal_piece(word, pattern, case))
        .collect()
}

/// One literal word, matched on word edges where it has them. `written`
/// is the entry it came from, for errors.
fn literal_piece(word: &str, written: &str, case: Case) -> Result<Piece, String> {
    let word = prose::normalize(word);
    let (Some(first), Some(last)) = (word.chars().next(), word.chars().next_back()) else {
        return Err(format!("`{written}`: words can't be empty"));
    };
    let (left, right) = (prose::is_word_char(first), prose::is_word_char(last));
    let matcher = if case == Case::Insensitive && !word.is_ascii() {
        // The word tables fold ASCII only; Unicode case folding needs a regex.
        let source = format!("(?i){}", regex::escape(&word));
        PieceMatcher::Regex(Regex::new(&source).map_err(|e| e.to_string())?)
    } else {
        PieceMatcher::Literal(word)
    };
    Ok(Piece {
        matcher,
        left,
        right,
    })
}

fn pattern_piece(pattern: &str, case: Case) -> Result<Piece, String> {
    // A pattern that already starts with the flag is left as written.
    let source = if case == Case::Insensitive && !pattern.starts_with("(?i)") {
        format!("(?i){pattern}")
    } else {
        pattern.to_owned()
    };
    let matcher = match Regex::new(&source) {
        Ok(regex) => PieceMatcher::Regex(regex),
        Err(linear) => {
            // Only lookaround and backreferences justify backtracking.
            let fancy = fancy_regex::RegexBuilder::new(&source)
                .backtrack_limit(BACKTRACK_LIMIT)
                .build()
                .map_err(|_| format!("invalid pattern `{pattern}`: {linear}"))?;
            PieceMatcher::Fancy(fancy)
        }
    };
    Ok(Piece {
        matcher,
        left: false,
        right: false,
    })
}

/// A rule file's text as the rule `test/rule`.
#[cfg(test)]
fn source(text: &str) -> RuleSource<'_> {
    RuleSource::new("test/rule", text)
}

/// Compiles one rule file's text, or says why it didn't load.
#[cfg(test)]
pub(crate) fn compile_one(text: &str) -> Result<RuleSet, String> {
    let compiled = RuleSet::compile([source(text)]);
    match compiled.errors.into_iter().next() {
        Some(e) => Err(e.to_string()),
        None => Ok(compiled.rules),
    }
}

/// Each match of the rule file `rule` in the Markdown `source`, with its
/// arguments.
#[cfg(test)]
pub(crate) fn found_by(rule: &str, source: &str) -> Vec<(String, Vec<String>)> {
    use crate::lint;
    use crate::scan::{Format, Options};

    let set = compile_one(rule).unwrap();
    lint::document(&set, Format::Markdown, source, Options::default())
        .issues
        .into_iter()
        .map(|i| (i.matched, i.args))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Engine, EntryRef, Form};

    #[test]
    fn a_rule_needs_a_matcher() {
        let e = compile_one("schema = 1\nmessage = \"m\"").unwrap_err();
        assert!(e.contains("nothing to match"), "{e}");
        assert!(e.contains("`repeat`, `consistent`,"), "{e}");
        assert!(e.ends_with("`metric`, `link-text`)"), "{e}");
    }

    #[test]
    fn heading_levels_need_headings_in_scope() {
        let e = compile_one(
            "schema = 1\nmessage = \"m\"\nwords = [\"a\"]\nscope = [\"paragraph\"]\nheading-levels = [1]",
        )
        .unwrap_err();
        assert!(e.contains("`heading-levels` chooses headings"), "{e}");
        compile_one("schema = 1\nmessage = \"m\"\nwords = [\"a\"]\nheading-levels = [1]").unwrap();
    }

    #[test]
    fn check_messages_name_the_check() {
        let e = compile_one(
            "schema = 1\nmessage = \"{count} words\"\nrepeat = true\nlimit = { max = 3 }",
        )
        .unwrap_err();
        assert!(
            e.contains("`repeat`: unknown placeholder `{count}` in message"),
            "{e}"
        );
        compile_one("schema = 1\nmessage = \"{count} words\"\nlimit = { max = 3 }").unwrap();
    }

    #[test]
    fn check_wants_share_the_matcher() {
        let set = compile_one(
            "schema = 1\nconsistent = [[\"a b\", \"ab\"]]\nacronyms = {}\nwords = [{ match = \"x\", message = \"m\" }]",
        )
        .unwrap();
        let m = &set.matcher;
        let entries: Vec<(EntryRef, u32)> =
            m.literals.targets().map(|t| (t.entry, t.tag)).collect();
        assert_eq!(
            entries,
            [
                (EntryRef::Entry(0), 0),
                (EntryRef::Check(0), 0),
                (EntryRef::Check(0), 1)
            ]
        );
        let patterns: Vec<(EntryRef, u32, bool)> = m
            .set_members
            .iter()
            .map(|m| (m.target.entry, m.target.tag, m.target.captures))
            .collect();
        assert_eq!(
            patterns,
            [(EntryRef::Check(1), 0, true), (EntryRef::Check(1), 1, true)]
        );
    }

    #[test]
    fn every_problem_in_a_rule_file_is_reported_once() {
        let compiled = RuleSet::compile([source(
            "schema = 1\nmessage = \"{sugestion}\"\nwords = [\"a\", \"b\", { match = \"c\", message = \"{mtach}\" }]\n\
             patterns = ['(x']\nexcept = [{ pattern = '(' }]",
        )]);
        // One error for the one file left out, holding each problem.
        assert_eq!(compiled.errors.len(), 1);
        let lines: Vec<String> = compiled.errors[0]
            .each()
            .iter()
            .map(Error::to_string)
            .collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        // The rule's message is wrong for "a" and "b" alike, so it shows
        // once, naming neither.
        assert_eq!(
            lines[0],
            "test/rule: unknown placeholder `{sugestion}` in message (did you mean `{suggestion}`?)"
        );
        assert_eq!(
            lines[1],
            "test/rule: `c`: unknown placeholder `{mtach}` in message (did you mean `{match}`?)"
        );
        assert!(
            lines[2].starts_with("test/rule: invalid pattern `(x`"),
            "{lines:?}"
        );
        assert!(
            lines[3].starts_with("test/rule: invalid except pattern `(`"),
            "{lines:?}"
        );
    }

    #[test]
    fn entries_without_any_message_are_errors() {
        let e = compile_one("schema = 1\nwords = [\"a\"]").unwrap_err();
        assert!(e.contains("has no message"), "{e}");
    }

    #[test]
    fn suggestions_get_a_default_message() {
        let set =
            compile_one("schema = 1\nwords = [{ match = \"a\", suggest = [\"b\"] }]").unwrap();
        let w = set.rules[0].wording(EntryRef::Entry(0)).unwrap();
        assert_eq!(w.render("a", "r", &[]), "Prefer: b.");
    }

    #[test]
    fn suggestion_placeholder_needs_suggestions() {
        let e =
            compile_one("schema = 1\nmessage = \"Use {suggestion}\"\nwords = [\"a\"]").unwrap_err();
        assert!(e.contains("has no `suggest`"), "{e}");
    }

    #[test]
    fn unsupported_schema_is_an_error() {
        let e = compile_one("schema = 2\nmessage = \"m\"\nwords = [\"a\"]").unwrap_err();
        assert!(e.contains("schema 2"), "{e}");
    }

    #[test]
    fn invalid_patterns_name_the_pattern() {
        let e = compile_one("schema = 1\nmessage = \"m\"\npatterns = [\"(a\"]").unwrap_err();
        assert!(e.contains("`(a`"), "{e}");
    }

    #[test]
    fn lookaround_falls_back_to_backtracking() {
        let set =
            compile_one("schema = 1\nmessage = \"m\"\npatterns = [\"fast(?= track)\"]").unwrap();
        assert_eq!(set.matcher.fancy.len(), 1);
        assert!(set.matcher.set.is_none());
    }

    #[test]
    fn broken_rules_are_left_out() {
        let good = source("schema = 1\nmessage = \"m\"\nwords = [\"a\"]");
        let bad = RuleSource {
            id: "test/bad".into(),
            origin: "bad.toml".into(),
            text: Cow::Borrowed("schema = 1\nwords = [\"b\"]"),
        };
        let compiled = RuleSet::compile([bad, good]);
        assert_eq!(compiled.errors.len(), 1);
        let set = compiled.rules;
        assert_eq!(set.len(), 1);
        let rules: Vec<RuleIndex> = set.matcher.literals.targets().map(|t| t.rule).collect();
        assert_eq!(rules, [RuleIndex::new(0)]);
    }

    #[test]
    fn patterns_too_large_to_filter_together_still_load() {
        let sources = [("test/few", "['a\\d']"), ("test/many", "['b\\d', 'c\\d']")]
            .into_iter()
            .map(|(id, patterns)| {
                RuleSource::new(
                    id,
                    format!("schema = 1\nmessage = \"m\"\npatterns = {patterns}"),
                )
            });
        let Compiled {
            rules: set,
            errors,
            warnings,
        } = RuleSet::compile_with(sources, 1);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(set.len(), 2);
        assert!(set.matcher.set.is_none());
        assert_eq!(set.matcher.set_members.len(), 3);
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("`test/many` has the most (2)"),
            "{warnings:?}"
        );
    }

    #[test]
    fn forms_show_what_runs() {
        let set = compile_one(
            r#"schema = 1
            message = "m"
            words = ["synerg{y,ies}", "etc.", "über"]
            patterns = ['\d+%', 'fast(?= track)', '(?i)a']"#,
        )
        .unwrap();
        let rule = &set.rules[0];
        let forms: Vec<Vec<Form>> = (0..6).map(|i| rule.forms(i).unwrap()).collect();
        let literal = |text: &str, right| Form {
            engine: Engine::Literal,
            text: text.into(),
            left: true,
            right,
        };
        assert_eq!(
            forms[0],
            [literal("synergy", true), literal("synergies", true)]
        );
        assert_eq!(forms[1], [literal("etc.", false)]);
        assert_eq!(forms[2][0].engine, Engine::Regex);
        assert_eq!(forms[2][0].text, "(?i)über");
        assert_eq!(forms[3][0].text, "(?i)\\d+%");
        assert_eq!(forms[4][0].engine, Engine::Backtracking);
        assert_eq!(forms[5][0].text, "(?i)a");
    }

    #[test]
    fn group_placeholders_need_groups() {
        let e =
            compile_one("schema = 1\nwords = [{ match = \"a\", message = \"{1}\" }]").unwrap_err();
        assert_eq!(
            e,
            "test/rule: `a`: unknown placeholder `{1}` in message \
             (only a pattern's groups are numbered, and this has none)"
        );
        let e =
            compile_one("schema = 1\nmessage = \"{2}\"\npatterns = ['(a)', '(b)(c)']").unwrap_err();
        assert!(e.contains("`(a)`: unknown placeholder `{2}`"), "{e}");
        let e = compile_one("schema = 1\npatterns = [{ match = '(a)', suggest = [\"{x}\"] }]")
            .unwrap_err();
        assert!(e.contains("`{x}` in suggestion"), "{e}");
        let e = compile_one("schema = 1\nmessage = \"m\"\npatterns = ['(?<rule>a)']").unwrap_err();
        assert!(e.contains("a group can't be named `rule`"), "{e}");
    }

    #[test]
    fn a_rule_message_with_groups_suits_patterns_with_them() {
        let set = compile_one(
            "schema = 1\nmessage = \"No {1}.\"\npatterns = ['(a)b', '(c)(d)', { match = 'e', message = \"m\" }]",
        )
        .unwrap();
        let targets: Vec<bool> = set
            .matcher
            .set_members
            .iter()
            .map(|m| m.target.captures)
            .collect();
        assert_eq!(targets, [true, true, false]);
    }

    #[test]
    fn an_unused_rule_message_is_still_checked() {
        let e = compile_one(
            "schema = 1\nmessage = \"{mtach}\"\nwords = [{ match = \"a\", message = \"m\" }]",
        )
        .unwrap_err();
        assert!(e.contains("did you mean `{match}`?"), "{e}");
    }

    #[test]
    fn except_patterns_stay_anchored() {
        let e = compile_one(
            "schema = 1\nmessage = \"m\"\nwords = [\"a\"]\nexcept = [{ pattern = 'a)|(b' }]",
        )
        .unwrap_err();
        assert!(e.contains("invalid except pattern `a)|(b`"), "{e}");
        let set = compile_one(
            "schema = 1\nmessage = \"m\"\nwords = [\"a\"]\nexcept = [{ pattern = 'x|y' }]",
        )
        .unwrap();
        let rule = &set.rules[0];
        assert!(rule.is_excepted("X"));
        assert!(!rule.is_excepted("xy"));
    }

    #[test]
    fn terms_need_text_and_bring_a_message() {
        let e = compile_one("schema = 1\nterms = [\" \"]").unwrap_err();
        assert!(e.contains("terms can't be empty"), "{e}");
        let set =
            compile_one("schema = 1\nterms = [{ term = \"a{b}\", match = [\"a b\"] }]").unwrap();
        let rule = &set.rules[0];
        let w = rule.wording(EntryRef::Entry(0)).unwrap();
        assert_eq!(w.suggestions("ab", "R", &[]), ["a{b}"]);
        let forms = rule.forms(0).unwrap();
        assert_eq!(
            forms.iter().map(|f| f.text.as_str()).collect::<Vec<_>>(),
            ["a{b}", "a b"]
        );
    }

    #[test]
    fn rules_are_found_by_id_or_name() {
        let sources = ["default/hedging", "default/jargon", "project/jargon"]
            .into_iter()
            .map(|id| RuleSource::new(id, "schema = 1\nmessage = \"m\"\nwords = [\"a\"]"));
        let set = RuleSet::compile(sources).rules;
        let index = |query| set.find(query).map(|r| r.index.as_usize());
        assert_eq!(index("default/jargon"), Ok(1));
        assert_eq!(index("hedging"), Ok(0));
        assert_eq!(
            set.find("jargon").unwrap_err().to_string(),
            "several rules are named `jargon`: `default/jargon`, `project/jargon`"
        );
        assert_eq!(
            set.find("default/hedgin").unwrap_err().to_string(),
            "no rule has the id `default/hedgin` (did you mean `default/hedging`?)"
        );
        assert_eq!(
            set.find("hedgin").unwrap_err().to_string(),
            "no rule has the id `hedgin` (did you mean `default/hedging`?)"
        );
    }

    #[test]
    fn names_come_from_stems() {
        assert_eq!(name_from_stem("needless-variants"), "Needless variants");
    }
}
