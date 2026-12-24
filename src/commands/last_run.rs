//! The issues a run numbered, kept so `--ignore-issues` means the issues
//! a person saw, even after they edit the files and the numbers move.
//!
//! The most recent runs are kept in the cache directory, each in a file
//! of its own, with the working directory and the paths it checked; a run
//! of the same paths from the same directory reads it back. So a check of
//! other paths, such as a commit hook's, doesn't lose the numbers a person
//! is working from. Keeping them is best effort: a run that can't write
//! still succeeds, and without its paths' run `--ignore-issues` numbers
//! the issues it finds itself.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::time::SystemTime;

use proserunner::ctx::Ctx;
use proserunner::report::{self, Document, Numbered};
use proserunner::rules::RuleSet;
use proserunner::walk;
use serde::{Deserialize, Serialize};

/// The directory in the cache that holds the runs.
const DIR: &str = "runs";

/// How many runs are kept: the most recently written.
const KEPT: usize = 20;

/// What a kept run is written in. Another is read as no run.
const VERSION: u32 = 1;

/// Which run: the working directory, and the paths checked (absolute,
/// sorted, `-` for standard input) with `--stdin-filename`'s.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Key {
    cwd: PathBuf,
    paths: Vec<PathBuf>,
}

impl Key {
    pub(crate) fn new(ctx: &Ctx, paths: &[PathBuf], stdin_filename: Option<&Path>) -> Key {
        let mut absolute: Vec<PathBuf> = paths
            .iter()
            .map(PathBuf::as_path)
            .chain(stdin_filename)
            .map(|p| {
                if p.as_os_str() == walk::STDIN {
                    p.to_path_buf()
                } else {
                    ctx.absolute(p)
                }
            })
            .collect();
        absolute.sort();
        absolute.dedup();
        Key {
            cwd: ctx.cwd.clone(),
            paths: absolute,
        }
    }

    /// The name of the file its run is kept in: a hash of it. The file
    /// holds the key too, so keys that share a hash read as no run, and a
    /// build that hashes differently only loses the runs kept before it.
    fn file(&self) -> String {
        let mut hasher = DefaultHasher::new();
        self.hash(&mut hasher);
        format!("{:016x}.json", hasher.finish())
    }
}

/// An issue as a run numbered and showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shown {
    pub number: usize,
    /// Absolute; `None` for standard input with no `--stdin-filename`.
    pub path: Option<PathBuf>,
    /// The path as shown.
    pub file: String,
    pub rule: String,
    /// As shown, with "…" for hidden text.
    pub matched: String,
}

/// A run as kept: its issues under their files, in the order it numbered
/// them, so the numbers and paths aren't written once per issue.
#[derive(Serialize, Deserialize)]
struct Kept<'run> {
    version: u32,
    key: Cow<'run, Key>,
    files: Vec<KeptFile<'run>>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct KeptFile<'run> {
    path: Option<Cow<'run, Path>>,
    file: Cow<'run, str>,
    /// Each issue's rule and match.
    issues: Vec<(Cow<'run, str>, Cow<'run, str>)>,
}

/// The issues of `documents`, as a report of them numbers them.
pub(crate) fn shown(rules: &RuleSet, documents: &[Document]) -> Vec<Shown> {
    report::numbered(rules, documents)
        .iter()
        .map(|n| Shown {
            number: n.number,
            path: n.document.path.clone(),
            file: n.document.display.clone(),
            rule: n.rule.id.clone(),
            matched: n.shown().into_owned(),
        })
        .collect()
}

/// Issues in number order, under their files. A report numbers each
/// file's issues in a row, so this keeps every number.
fn kept<'run>(numbered: &[Numbered<'run>]) -> Vec<KeptFile<'run>> {
    let mut files: Vec<KeptFile<'run>> = Vec::new();
    for n in numbered {
        let issue = (Cow::Borrowed(n.rule.id.as_str()), n.shown());
        match files.last_mut() {
            Some(f) if f.file == n.document.display => f.issues.push(issue),
            _ => files.push(KeptFile {
                path: n.document.path.as_deref().map(Cow::Borrowed),
                file: Cow::Borrowed(&n.document.display),
                issues: vec![issue],
            }),
        }
    }
    files
}

/// Kept issues, numbered again from 1.
fn numbered(files: Vec<KeptFile<'_>>) -> Vec<Shown> {
    let mut shown = Vec::new();
    for f in files {
        for (rule, matched) in f.issues {
            shown.push(Shown {
                number: shown.len() + 1,
                path: f.path.as_deref().map(Path::to_path_buf),
                file: f.file.clone().into_owned(),
                rule: rule.into_owned(),
                matched: matched.into_owned(),
            });
        }
    }
    shown
}

/// Keeps the numbers of the issues of `documents` as the last run of
/// `key`, if it can, and drops all but the [`KEPT`] most recent runs.
pub(crate) fn save(ctx: &Ctx, key: &Key, rules: &RuleSet, documents: &[Document]) {
    let Some(cache) = &ctx.cache_dir else {
        return;
    };
    let kept = Kept {
        version: VERSION,
        key: Cow::Borrowed(key),
        files: kept(&report::numbered(rules, documents)),
    };
    let dir = cache.join(DIR);
    let written = replace(&dir, &key.file(), |out| {
        serde_json::to_writer(out, &kept).map_err(io::Error::from)
    });
    if let Ok(path) = written {
        prune(&dir, &path);
    }
}

/// Writes `name` in `dir` with `write`, through a temporary file, so a
/// reader never sees half of it, and returns its path. Unlike a settings
/// file, it doesn't wait for the disk: a crash costs at most one run's
/// numbers.
fn replace(
    dir: &Path,
    name: &str,
    write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>,
) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let path = dir.join(name);
    let tmp = dir.join(format!(".{name}.{}.tmp", process::id()));
    let written = File::create(&tmp)
        .and_then(|file| {
            let mut out = BufWriter::new(file);
            write(&mut out)?;
            out.flush()
        })
        .and_then(|()| fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.map(|()| path)
}

/// Removes the runs in `dir` past the [`KEPT`] most recently written,
/// never `newest`, the one just written.
fn prune(dir: &Path, newest: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut older: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let written = fs::metadata(&path).ok()?.modified().ok()?;
            let run = path.extension()? == "json" && path != newest;
            run.then_some((written, path))
        })
        .collect();
    if older.len() < KEPT {
        return;
    }
    older.sort_by_key(|&(written, _)| Reverse(written));
    for (_, path) in &older[KEPT - 1..] {
        let _ = fs::remove_file(path);
    }
}

/// The issues the last run of `key` numbered, or `None` when none was
/// kept.
pub(crate) fn load(ctx: &Ctx, key: &Key) -> Option<Vec<Shown>> {
    let path = ctx.cache_dir.as_ref()?.join(DIR).join(key.file());
    let kept: Kept<'_> = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
    (kept.version == VERSION && *kept.key == *key).then(|| numbered(kept.files))
}

#[cfg(test)]
mod tests {
    use proserunner::lint;
    use proserunner::rules;
    use proserunner::scan::{Format, Options};

    use super::*;

    #[test]
    fn kept_issues_number_again_as_they_were() {
        let rules = RuleSet::compile(rules::builtin()).rules;
        let document = |file: &str, source: &str| {
            let linted = lint::document(&rules, Format::Markdown, source, Options::default());
            let path = Some(PathBuf::from(format!("/w/{file}")));
            Document::new(file.into(), path, source.into(), linted.issues)
        };
        let documents = [
            document("a.md", "We utilize the the tool."),
            document("b.md", "Clean text."),
            document("c.md", "We utilize it."),
        ];
        let shown = shown(&rules, &documents);
        assert_eq!(shown.len(), 3);
        let issues = report::numbered(&rules, &documents);
        let files = kept(&issues);
        assert_eq!(files.len(), 2);
        assert_eq!(numbered(files), shown);
    }

    #[test]
    fn only_the_most_recent_runs_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for i in 0..KEPT + 5 {
            paths.push(
                replace(dir.path(), &format!("{i}.json"), |out| out.write_all(b"{}")).unwrap(),
            );
        }
        let newest = &paths[0];
        prune(dir.path(), newest);
        let left = fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(left, KEPT);
        assert!(newest.exists());
    }
}
