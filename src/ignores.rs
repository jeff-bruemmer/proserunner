//! Ignore lists: `ignores.toml`, one per scope, written by proserunner.
//!
//! ```toml
//! schema = 1
//! accept = ["hopefully"]           # whole matches to ignore everywhere
//!
//! [[issue]]                         # one rule's match in one file
//! file = "docs/api.md"
//! rule = "default/pompous-diction"
//! match = "utilize"
//! line = 42                         # optional: only on this line
//! ```
//!
//! Matches compare like `accept`: whole, ignoring case and runs of
//! whitespace. An `[[issue]]` without `rule` applies to every rule.
//!
//! A relative `file` is relative to the project root in a project's list,
//! and to the working directory in the global list. proserunner writes
//! global entries with absolute (`~/…`) paths, so they work from anywhere;
//! a relative one, such as a migrated 0.8 entry, is never stale, since
//! whether its file exists depends on where a run is.
//!
//! Edits go through `toml_edit`, so comments people add survive, and a
//! file that doesn't parse is never written: the edit fails instead.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, Value};

use crate::ctx::{self, Ctx, ListScope};
use crate::error::{Error, Mistake, Result};
use crate::prose;
use crate::scan;
use crate::settings;
use crate::store;

/// An ignore list's name, in the user config directory and in
/// `.proserunner/`.
pub const FILE: &str = "ignores.toml";

/// The only ignore-file format this version reads.
pub const SCHEMA: u32 = 1;

const NEW_FILE: &str = "\
# Written by `proserunner ignore` and `--ignore-issues`. Comments you add
# are kept.
schema = 1
";

const LIST: store::Kind = store::Kind {
    name: FILE,
    new: NEW_FILE,
    check: |text| parse(text).map(drop).map_err(String::from),
};

/// A proserunner ignore list, written by `proserunner ignore` and
/// `--ignore-issues`.
#[derive(Debug, Default, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[cfg_attr(test, schemars(title = "proserunner ignore list"))]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct IgnoreFile {
    /// The format version: 1.
    #[cfg_attr(test, schemars(extend("const" = 1)))]
    pub schema: u32,
    /// Matches never reported, compared whole and in any case.
    #[serde(default)]
    pub accept: Vec<String>,
    /// Matches not reported in one file.
    #[serde(default)]
    pub issue: Vec<Entry>,
}

impl IgnoreFile {
    /// How many entries it has: `accept` and `[[issue]]` together.
    pub fn len(&self) -> usize {
        self.accept.len() + self.issue.len()
    }

    /// True when it has no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One `[[issue]]`: a match not to report in one file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct Entry {
    /// The file: relative to the project root in a project's list, and to
    /// the working directory in the global one.
    pub file: String,
    /// The rule's id. Without one, the match is ignored for every rule.
    pub rule: Option<String>,
    /// The match, compared whole and in any case.
    #[serde(rename = "match")]
    pub matched: String,
    /// Only on this line.
    pub line: Option<usize>,
}

impl Entry {
    /// An entry for `matched` anywhere in `file`.
    pub fn new(file: String, rule: Option<String>, matched: String) -> Self {
        Entry {
            file,
            rule,
            matched,
            line: None,
        }
    }

    /// Where the entry applies: `file`, or `file:line`.
    pub fn place(&self) -> String {
        match self.line {
            Some(line) => format!("{}:{line}", self.file),
            None => self.file.clone(),
        }
    }

    fn same(&self, other: &Entry) -> bool {
        self.file == other.file
            && self.rule == other.rule
            && self.line == other.line
            && key(&self.matched) == key(&other.matched)
    }
}

/// How matches compare: whitespace collapsed, case ignored, and hidden
/// text the same whether it's shown as "…" or held as a placeholder.
pub fn key(s: &str) -> String {
    prose::normalize(s)
        .to_lowercase()
        .replace(scan::PLACEHOLDER, "…")
}

/// Parses an ignore list's text and checks it. The error is a message for
/// [`Error::config`].
pub fn parse(text: &str) -> Result<IgnoreFile, Mistake> {
    let file: IgnoreFile = settings::parse(text)?;
    settings::check_schema(file.schema, SCHEMA)?;
    if file.accept.iter().any(|a| a.trim().is_empty()) {
        return Err("`accept` entries can't be empty".into());
    }
    if let Some(e) = file
        .issue
        .iter()
        .find(|e| e.file.trim().is_empty() || e.matched.trim().is_empty())
    {
        return Err(format!(
            "every [[issue]] needs a `file` and a `match` (found file = {:?}, match = {:?})",
            e.file, e.matched
        )
        .into());
    }
    Ok(file)
}

/// [`parse`], with the error naming `origin`, the list's path as shown.
fn parsed(text: &str, origin: &str) -> Result<IgnoreFile> {
    parse(text).map_err(|m| Error::config(origin, m))
}

/// Where a scope keeps its list.
pub fn path(ctx: &Ctx, scope: &ListScope) -> Result<PathBuf> {
    Ok(scope.dir(ctx)?.join(FILE))
}

/// A scope's list, or `None` when it has none.
pub fn read(ctx: &Ctx, scope: &ListScope) -> Result<Option<IgnoreFile>> {
    let path = path(ctx, scope)?;
    match fs::read_to_string(&path) {
        Ok(text) => parsed(&text, &ctx.display(&path)).map(Some),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(&path, e)),
    }
}

/// The absolute path an entry's `file` names.
pub fn resolve(ctx: &Ctx, scope: &ListScope, file: &str) -> PathBuf {
    let base = match scope {
        ListScope::Project(root) => root.as_path(),
        ListScope::Global => ctx.cwd.as_path(),
    };
    ctx.resolve(base, file)
}

/// How a new entry names the file at absolute `path`: relative to the
/// root in a project (when the file is inside it), otherwise `~/…` or
/// absolute. Inside means a whole-component prefix, so `/x/proj-old` isn't
/// inside `/x/proj`.
pub fn file_for(ctx: &Ctx, scope: &ListScope, path: &Path) -> String {
    match scope {
        ListScope::Project(root) => match path.strip_prefix(root) {
            Ok(rel) => ctx::slashed(rel),
            Err(_) => ctx.portable(path),
        },
        ListScope::Global => ctx.portable(path),
    }
}

/// Entries whose file no longer exists.
pub fn stale<'a>(ctx: &Ctx, scope: &ListScope, list: &'a IgnoreFile) -> Vec<&'a Entry> {
    list.issue
        .iter()
        .filter(|e| is_stale(ctx, scope, e))
        .collect()
}

/// Whether an entry's file no longer exists. A relative `file` in the
/// global list never is: it's relative to wherever a run is, so it may be
/// there from another directory. Nor is a `~/` one when there's no home
/// directory to look in.
pub fn is_stale(ctx: &Ctx, scope: &ListScope, entry: &Entry) -> bool {
    let in_home = entry.file.starts_with("~/");
    let absolute = in_home || Path::new(&entry.file).is_absolute();
    if (*scope == ListScope::Global && !absolute) || (in_home && ctx.home.is_none()) {
        return false;
    }
    !resolve(ctx, scope, &entry.file).exists()
}

// ---------------------------------------------------------------------
// Editing.

/// A scope's list, open for editing. The TOML document is the only copy;
/// each edit reads the list from it.
#[derive(Debug)]
pub struct Store {
    /// The path as shown.
    origin: String,
    doc: DocumentMut,
    changed: bool,
}

/// Runs `f` on a scope's list while holding the lock, then saves the list
/// if `f` changed it. Fails while the scope has 0.8 settings to convert.
pub fn edit<T>(ctx: &Ctx, scope: &ListScope, f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
    store::edit(ctx, scope, &LIST, |text, origin| {
        let mut store = Store::open(text, origin)?;
        let out = f(&mut store)?;
        Ok((out, store.changed.then(|| store.doc.to_string())))
    })
}

impl Store {
    fn open(text: &str, origin: &str) -> Result<Store> {
        let doc = text
            .parse::<DocumentMut>()
            .map_err(|e| Error::config(origin, e.to_string().trim_end().to_owned()))?;
        Ok(Store {
            origin: origin.to_owned(),
            doc,
            changed: false,
        })
    }

    /// The list as the document reads now.
    fn list(&self) -> Result<IgnoreFile> {
        parsed(&self.doc.to_string(), &self.origin)
    }

    /// Adds a whole match to ignore everywhere. False if it's already there.
    pub fn add_accept(&mut self, word: &str) -> bool {
        let word = prose::normalize(word);
        let k = key(&word);
        let accept = self
            .doc
            .entry("accept")
            .or_insert_with(|| toml_edit::value(Array::new()));
        let Some(array) = accept.as_array_mut() else {
            return false;
        };
        if array.iter().filter_map(Value::as_str).any(|a| key(a) == k) {
            return false;
        }
        array.push(word.as_str());
        self.changed = true;
        true
    }

    /// Removes a whole match. False if it wasn't there.
    pub fn remove_accept(&mut self, word: &str) -> bool {
        let k = key(word);
        let Some(array) = self.doc.get_mut("accept").and_then(Item::as_array_mut) else {
            return false;
        };
        let before = array.len();
        array.retain(|v| v.as_str().is_none_or(|s| key(s) != k));
        let removed = array.len() < before;
        self.changed |= removed;
        removed
    }

    /// Adds issue entries, leaving out each that's already there; returns
    /// how many it added. The list is read once, however many there are.
    pub fn add_issues(&mut self, entries: impl IntoIterator<Item = Entry>) -> Result<usize> {
        let mut listed = self.list()?.issue;
        let mut added = 0;
        for entry in entries {
            if listed.iter().any(|e| e.same(&entry)) {
                continue;
            }
            if let Some(tables) = self.issue_tables() {
                tables.push(table_for(&entry));
            }
            listed.push(entry);
            added += 1;
        }
        self.changed |= added > 0;
        Ok(added)
    }

    /// Keeps the issue entries `keep` accepts; returns how many went.
    pub fn retain_issues(&mut self, keep: impl Fn(&Entry) -> bool) -> Result<usize> {
        let keeps: Vec<bool> = self.list()?.issue.iter().map(keep).collect();
        let removed = keeps.iter().filter(|kept| !**kept).count();
        if removed == 0 {
            return Ok(0);
        }
        if let Some(tables) = self.issue_tables() {
            // The tables are the entries just read, in the same order.
            let mut keeps = keeps.into_iter();
            tables.retain(|_| keeps.next().unwrap_or(true));
        }
        self.changed = true;
        Ok(removed)
    }

    /// Removes everything; returns how many entries went.
    pub fn clear(&mut self) -> Result<usize> {
        let n = self.list()?.len();
        if n > 0 {
            self.doc.remove("accept");
            self.doc.remove("issue");
            self.changed = true;
        }
        Ok(n)
    }

    /// The `[[issue]]` tables, made an array of tables if they were
    /// written inline (`issue = [{ … }]`).
    fn issue_tables(&mut self) -> Option<&mut ArrayOfTables> {
        if self
            .doc
            .get("issue")
            .and_then(Item::as_array_of_tables)
            .is_none()
        {
            let tables = match self.doc.remove("issue") {
                None | Some(Item::None) => ArrayOfTables::new(),
                // toml_edit won't convert an empty array.
                Some(Item::Value(Value::Array(a))) if a.is_empty() => ArrayOfTables::new(),
                Some(item) => match item.into_array_of_tables() {
                    Ok(tables) => tables,
                    Err(item) => {
                        self.doc.insert("issue", item);
                        return None;
                    }
                },
            };
            self.doc.insert("issue", Item::ArrayOfTables(tables));
        }
        self.doc
            .get_mut("issue")
            .and_then(Item::as_array_of_tables_mut)
    }
}

fn table_for(entry: &Entry) -> Table {
    let mut t = Table::new();
    t.insert("file", toml_edit::value(entry.file.as_str()));
    if let Some(rule) = &entry.rule {
        t.insert("rule", toml_edit::value(rule.as_str()));
    }
    t.insert("match", toml_edit::value(entry.matched.as_str()));
    if let Some(line) = entry.line {
        t.insert("line", toml_edit::value(line as i64));
    }
    t
}

// ---------------------------------------------------------------------
// Applying.

/// Every ignore that applies to a run, with files resolved.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct Ignores {
    /// Keys (see [`key`]), each with the list it's in, as shown.
    pub accept: HashMap<String, String>,
    /// `[[issue]]` entries, by the absolute path of their file.
    pub issues: HashMap<PathBuf, Vec<Ignored>>,
}

/// An `[[issue]]` entry, filed under its file's absolute path.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Ignored {
    /// The rule's id; `None` for every rule.
    pub rule: Option<String>,
    /// A key (see [`key`]).
    pub matched: String,
    /// Only on this line.
    pub line: Option<usize>,
    /// The list it's in, as shown.
    pub origin: String,
}

impl Ignored {
    /// `entry`, from the list `origin` (as shown), as a run applies it.
    pub fn new(entry: &Entry, origin: String) -> Self {
        Ignored {
            rule: entry.rule.clone(),
            matched: key(&entry.matched),
            line: entry.line,
            origin,
        }
    }

    /// Whether this entry hides a match of `rule` with key `key` (see
    /// [`key`]) on `line`. `line` is called only when the entry has one.
    pub fn hides(&self, rule: &str, key: &str, line: impl FnOnce() -> Option<usize>) -> bool {
        self.matched == key
            && self.rule.as_deref().is_none_or(|r| r == rule)
            && self.line.is_none_or(|n| Some(n) == line())
    }
}

impl Ignores {
    /// Adds `entries`, from the list at `scope` shown as `origin`, to what
    /// applies to a run.
    pub fn insert(
        &mut self,
        ctx: &Ctx,
        scope: &ListScope,
        origin: &str,
        entries: impl IntoIterator<Item = Entry>,
    ) {
        for entry in entries {
            let path = resolve(ctx, scope, &entry.file);
            self.insert_at(path, entry, origin);
        }
    }

    /// Adds `entry`, filed under `path`, the absolute path it applies to,
    /// from the list shown as `origin`.
    #[doc(hidden)]
    pub fn insert_at(&mut self, path: PathBuf, entry: Entry, origin: &str) {
        self.issues
            .entry(path)
            .or_default()
            .push(Ignored::new(&entry, origin.to_owned()));
    }

    /// Whether any ignore for `path` hides a match of `rule` with key `key`
    /// (see [`key`]).
    pub fn hides_issue(&self, rule: &str, key: &str, path: &Path) -> bool {
        self.issues
            .get(path)
            .is_some_and(|entries| entries.iter().any(|e| e.hides(rule, key, || None)))
    }
}

/// The lists of `scopes`, merged.
pub fn load(ctx: &Ctx, scopes: &[ListScope]) -> Result<Ignores> {
    let mut ignores = Ignores::default();
    for scope in scopes {
        let Some(list) = read(ctx, scope)? else {
            continue;
        };
        let origin = ctx.display(&path(ctx, scope)?);
        ignores
            .accept
            .extend(list.accept.iter().map(|a| (key(a), origin.clone())));
        ignores.insert(ctx, scope, &origin, list.issue);
    }
    Ok(ignores)
}

/// `1,3,5-7` as sorted ranges that don't overlap. Ranges stay ranges, so
/// `1-99999999999` costs nothing.
pub fn parse_numbers(s: &str) -> Result<Vec<RangeInclusive<usize>>, Mistake> {
    let number = |t: &str| -> Result<usize, String> {
        match t.trim().parse::<usize>() {
            Ok(0) | Err(_) => Err(format!(
                "`{}` isn't an issue number: use numbers from 1, like 1,3,5-7",
                t.trim()
            )),
            Ok(n) => Ok(n),
        }
    };
    let mut ranges = Vec::new();
    let parts = s.split(',').map(str::trim).filter(|p| !p.is_empty());
    for part in parts {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (number(a)?, number(b)?);
                if a > b {
                    return Err(format!("`{part}`: a range goes from low to high").into());
                }
                ranges.push(a..=b);
            }
            None => {
                let n = number(part)?;
                ranges.push(n..=n);
            }
        }
    }
    if ranges.is_empty() {
        return Err("no issue numbers given".into());
    }
    ranges.sort_unstable_by_key(|r| *r.start());
    let mut out: Vec<RangeInclusive<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match out.last_mut() {
            Some(last) if *r.start() <= last.end().saturating_add(1) => {
                *last = *last.start()..=*last.end().max(r.end());
            }
            _ => out.push(r),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::slice;

    use super::*;

    fn ctx(dir: &Path) -> Ctx {
        Ctx::new(dir.join("work"), Some(dir.join("home")), None, false)
    }

    fn entry(file: &str, matched: &str) -> Entry {
        Entry {
            file: file.into(),
            rule: Some("default/jargon".into()),
            matched: matched.into(),
            line: None,
        }
    }

    #[test]
    fn keys_ignore_case_spacing_and_how_hidden_text_is_shown() {
        assert_eq!(key("Due to\n the  FACT"), "due to the fact");
        assert_eq!(key("See \u{1A} for"), key("See … for"));
    }

    #[test]
    fn home_entries_arent_stale_without_a_home() {
        let dir = tempfile::tempdir().unwrap();
        let gone = entry("~/gone.md", "utilize");
        let mut ctx = ctx(dir.path());
        assert!(is_stale(&ctx, &ListScope::Global, &gone));
        ctx.home = None;
        let project = ListScope::Project(dir.path().join("work"));
        assert!(!is_stale(&ctx, &ListScope::Global, &gone));
        assert!(!is_stale(&ctx, &project, &gone));
    }

    #[test]
    fn strict_parsing() {
        assert!(
            parse("schema = 1\naccep = []")
                .unwrap_err()
                .contains("unknown field `accep`")
        );
        assert!(
            parse("schema = 1\n[[issue]]\nfile = \"a.md\"")
                .unwrap_err()
                .contains("match")
        );
        assert!(
            parse("schema = 1\n[[issue]]\nfile = \"\"\nmatch = \"x\"")
                .unwrap_err()
                .contains("needs a `file`")
        );
        assert!(parse("schema = 3").unwrap_err().contains("schema 3"));
        parse("schema = 1\nissue = [{ file = \"a.md\", match = \"x\" }]").unwrap();
    }

    #[test]
    fn edits_keep_comments_and_reparse() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let scope = ListScope::Global;
        let path = path(&ctx, &scope).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            "schema = 1\n# Product names.\naccept = [\"Kubernetes\"]\n",
        )
        .unwrap();

        edit(&ctx, &scope, |s| {
            assert!(s.add_accept("hopefully"));
            assert!(!s.add_accept("KUBERNETES"));
            let entries = [
                entry("~/a.md", "utilize"),
                entry("~/a.md", "Utilize"),
                entry("~/b.md", "leverage"),
            ];
            assert_eq!(s.add_issues(entries)?, 2);
            assert_eq!(s.add_issues([entry("~/b.md", "LEVERAGE")])?, 0);
            Ok(())
        })
        .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# Product names."), "{text}");
        let list = parse(&text).unwrap();
        assert_eq!(list.accept, ["Kubernetes", "hopefully"]);
        assert_eq!(list.issue.len(), 2);

        edit(&ctx, &scope, |s| {
            assert!(s.remove_accept("kubernetes"));
            assert!(!s.remove_accept("absent"));
            assert_eq!(s.retain_issues(|e| e.file != "~/a.md")?, 1);
            Ok(())
        })
        .unwrap();
        let list = parse(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(list.accept, ["hopefully"]);
        assert_eq!(list.issue, [entry("~/b.md", "leverage")]);

        assert_eq!(edit(&ctx, &scope, Store::clear).unwrap(), 2);
        assert!(
            parse(&fs::read_to_string(&path).unwrap())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn inline_issue_arrays_are_kept_when_adding() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let path = path(&ctx, &ListScope::Global).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let inline = [
            (
                "schema = 1\nissue = [{ file = \"a.md\", match = \"x\" }]\n",
                2,
            ),
            ("schema = 1\nissue = []\n", 1),
        ];
        for (text, after) in inline {
            fs::write(&path, text).unwrap();
            edit(&ctx, &ListScope::Global, |s| {
                s.add_issues([entry("b.md", "y")])
            })
            .unwrap();
            let list = parse(&fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(list.issue.len(), after, "{text}");
        }
    }

    #[test]
    fn a_written_entry_reads_back_to_the_same_ignore() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let scope = ListScope::Global;
        let path = path(&ctx, &scope).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        edit(&ctx, &scope, |s| {
            assert!(s.add_accept("Utilize"));
            assert_eq!(s.add_issues([entry("~/a.md", "Leverage")])?, 1);
            Ok(())
        })
        .unwrap();

        let ignores = load(&ctx, slice::from_ref(&scope)).unwrap();
        assert!(ignores.accept.contains_key(&key("utilize")));
        let file = dir.path().join("home/a.md");
        assert!(ignores.hides_issue("default/jargon", &key("leverage"), &file));
        assert!(!ignores.hides_issue("default/other", &key("leverage"), &file));
        assert!(!ignores.hides_issue(
            "default/jargon",
            &key("leverage"),
            &dir.path().join("home/b.md")
        ));
    }

    #[test]
    fn a_file_that_doesnt_parse_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let path = path(&ctx, &ListScope::Global).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let broken = "schema = 1\naccept = [\"a\"\n";
        fs::write(&path, broken).unwrap();
        let e = edit(&ctx, &ListScope::Global, |s| Ok(s.add_accept("b"))).unwrap_err();
        assert!(e.to_string().contains("ignores.toml"), "{e}");
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    }

    #[test]
    fn files_are_named_relative_to_the_project_root() {
        let ctx = Ctx::new("/x/proj/docs".into(), Some("/home/me".into()), None, false);
        let project = ListScope::Project("/x/proj".into());
        assert_eq!(
            file_for(&ctx, &project, Path::new("/x/proj/docs/a.md")),
            "docs/a.md"
        );
        // A sibling whose name starts the same isn't inside the project.
        assert_eq!(
            file_for(&ctx, &project, Path::new("/x/proj-old/a.md")),
            "/x/proj-old/a.md"
        );
        assert_eq!(
            file_for(&ctx, &ListScope::Global, Path::new("/home/me/n.md")),
            "~/n.md"
        );
        assert_eq!(
            resolve(&ctx, &project, "docs/a.md"),
            Path::new("/x/proj/docs/a.md")
        );
        assert_eq!(
            resolve(&ctx, &ListScope::Global, "a.md"),
            Path::new("/x/proj/docs/a.md")
        );
        assert_eq!(
            resolve(&ctx, &ListScope::Global, "~/n.md"),
            Path::new("/home/me/n.md")
        );
    }

    #[test]
    fn an_ignore_hides_its_rules_match_on_its_line() {
        let ignored = |rule: Option<&str>, line| {
            let mut e = entry("a.md", "Due  to");
            e.rule = rule.map(str::to_owned);
            e.line = line;
            Ignored::new(&e, "ignores.toml".into())
        };
        let on = |n| move || Some(n);
        let any_rule = ignored(None, None);
        assert!(any_rule.hides("default/jargon", "due to", on(1)));
        assert!(any_rule.hides("default/hedging", "due to", on(1)));
        assert!(!any_rule.hides("default/jargon", "due", on(1)));
        let one_rule = ignored(Some("default/jargon"), None);
        assert!(one_rule.hides("default/jargon", "due to", on(1)));
        assert!(!one_rule.hides("default/hedging", "due to", on(1)));
        let one_line = ignored(Some("default/jargon"), Some(3));
        assert!(one_line.hides("default/jargon", "due to", on(3)));
        assert!(!one_line.hides("default/jargon", "due to", on(4)));
        assert!(!one_line.hides("default/jargon", "due to", || None));
        // Without a line, the entry never asks for one.
        assert!(one_rule.hides("default/jargon", "due to", || unreachable!()));
    }

    #[test]
    #[expect(
        clippy::single_range_in_vec_init,
        reason = "the ranges `parse_numbers` gives, not a range's numbers"
    )]
    fn issue_numbers() {
        assert_eq!(parse_numbers("3,1,2-4").unwrap(), [1..=4]);
        assert_eq!(parse_numbers(" 5 ").unwrap(), [5..=5]);
        assert_eq!(parse_numbers("7,1-2,5").unwrap(), [1..=2, 5..=5, 7..=7]);
        assert_eq!(
            parse_numbers("2-99999999999").unwrap(),
            [2..=99_999_999_999]
        );
        assert!(parse_numbers("0").is_err());
        assert!(parse_numbers("x").is_err());
        assert!(parse_numbers("4-2").is_err());
        assert!(parse_numbers(",").is_err());
    }
}
