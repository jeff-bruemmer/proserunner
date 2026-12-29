//! Finds the files to check. Directories are walked with gitignore rules:
//! `.proserunnerignore`, `.ignore` and, inside a git repository,
//! `.gitignore` at any level, then git's `info/exclude` and global
//! excludes file, plus `--exclude` and config `exclude` patterns.
//! `--force-exclude` applies proserunner's own of these to files named
//! directly: `--exclude`, config `exclude` and `.proserunnerignore`. The
//! patterns are one [`Paths`], so they exclude the same files either way. The ignore files that belong
//! to git and other tools stay with the walker that reads them, and so
//! does skipping hidden files, which those files can undo.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};
use std::fmt::{self, Debug, Formatter};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::{Match, WalkBuilder};

use crate::config::Paths;
use crate::ctx;
use crate::english;
use crate::error::{Error, Result};
use crate::scan::Format;

/// Files larger than this are skipped.
pub const MAX_FILE_BYTES: u64 = 10_000_000;

/// The path that means standard input.
pub const STDIN: &str = "-";

/// Something to check.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[expect(clippy::exhaustive_enums, reason = "closed: standard input or a file")]
pub enum Input {
    /// Standard input.
    Stdin,
    /// A file, named or found in a directory.
    File {
        /// As named, or under the directory named.
        path: PathBuf,
        /// What to read it as.
        format: Format,
        /// Whether it was named directly, and not only found in a
        /// directory.
        named: bool,
    },
}

/// What [`inputs`] found.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct Walk {
    /// Each once, in the order found, however each was named.
    pub inputs: Vec<Input>,
    /// What a directory walk skipped, with the reason: files too large,
    /// directories or ignore files it couldn't read, and a directory named
    /// with nothing to check in it.
    pub skipped: Vec<String>,
}

/// A walk underway, and what's in its inputs, so a repeat is found in
/// constant time.
#[derive(Default)]
struct Walking {
    walk: Walk,
    /// Each input's absolute path, or `None` for standard input, and its
    /// place in the inputs, so a file named two ways (`a.md`, `./a.md`)
    /// comes once.
    seen: HashMap<Option<PathBuf>, usize>,
}

impl Walking {
    /// Adds `input`, whose absolute path is `key`, unless it's there
    /// already. A file both found and named counts as named.
    fn push(&mut self, input: Input, key: Option<PathBuf>) {
        let inputs = &mut self.walk.inputs;
        match self.seen.entry(key) {
            Entry::Vacant(new) => {
                new.insert(inputs.len());
                inputs.push(input);
            }
            Entry::Occupied(old) => {
                if let Input::File { named: true, .. } = input
                    && let Some(Input::File { named, .. }) = inputs.get_mut(*old.get())
                {
                    *named = true;
                }
            }
        }
    }
}

/// The format of the file at a path (absolute), from config and its
/// extension, or `None` when proserunner doesn't read it.
pub type FormatOf<'walk> = &'walk dyn Fn(&Path) -> Option<Format>;

/// What keeps a file from being checked, and what it's checked as.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct Filters<'walk> {
    /// Files to leave out: config `exclude` and `--exclude`.
    pub exclude: Option<&'walk Paths>,
    /// Apply it, and `.proserunnerignore`, to files named directly too.
    pub force: bool,
    /// What each file is read as. A file it has no format for is skipped
    /// when found, and an error when named.
    pub format: FormatOf<'walk>,
    /// What a file found in a directory is read as, where that differs.
    /// `None` leaves out source code: a directory of it is rarely meant as
    /// prose, while a file someone names is.
    pub found: Option<FormatOf<'walk>>,
    /// `--stdin-filename`: what `force` checks for standard input.
    pub stdin_name: Option<&'walk Path>,
    /// What relative paths are relative to.
    pub cwd: &'walk Path,
}

impl<'walk> Filters<'walk> {
    /// Filters that exclude nothing and check standard input as no file.
    /// Assign the other fields to exclude more.
    pub fn new(cwd: &'walk Path, format: FormatOf<'walk>) -> Self {
        Filters {
            exclude: None,
            force: false,
            format,
            found: None,
            stdin_name: None,
            cwd,
        }
    }

    /// The format of the file a walk found at `path` (absolute).
    fn format_found(&self, path: &Path) -> Option<Format> {
        match self.found {
            Some(found) => found(path),
            None => (self.format)(path).filter(|f| !f.is_code()),
        }
    }

    /// Whether a pattern excludes the file at `path` (absolute).
    fn excludes(&self, path: &Path) -> bool {
        self.exclude.is_some_and(|e| e.is_match(path))
    }
}

impl Debug for Filters<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Filters")
            .field("exclude", &self.exclude)
            .field("force", &self.force)
            .field("stdin_name", &self.stdin_name)
            .field("cwd", &self.cwd)
            .finish_non_exhaustive()
    }
}

/// The inputs named by `paths`, in order, without duplicates. A file
/// named directly is checked unless `force` excludes it; it's an error if
/// it doesn't exist, is too large, or isn't a supported type.
pub fn inputs(paths: &[PathBuf], filters: Filters<'_>) -> Result<Walk> {
    let mut walk = Walking::default();
    let mut named = Named::default();
    for path in paths {
        if path.as_os_str() == STDIN {
            let excluded = match filters.stdin_name {
                Some(name) if filters.force => {
                    named.excluded(&ctx::absolute(filters.cwd, name), filters)
                }
                _ => false,
            };
            if !excluded {
                walk.push(Input::Stdin, None);
            }
            continue;
        }
        let meta = fs::metadata(path).map_err(|e| match e.kind() {
            ErrorKind::NotFound => Error::NotFound(path.clone()),
            _ => Error::io(path, e),
        })?;
        if meta.is_dir() {
            walk_dir(path, filters, &mut walk)?;
            continue;
        }
        let absolute = ctx::absolute(filters.cwd, path);
        if filters.force && named.excluded(&absolute, filters) {
            continue;
        }
        let format = (filters.format)(&absolute).ok_or_else(|| Error::Unsupported(path.clone()))?;
        if meta.len() > MAX_FILE_BYTES {
            return Err(Error::TooLarge(path.clone()));
        }
        let input = Input::File {
            path: path.clone(),
            format,
            named: true,
        };
        walk.push(input, Some(absolute));
    }
    Ok(walk.walk)
}

/// proserunner's own ignore file, which outranks the others.
pub const IGNORE_FILE: &str = ".proserunnerignore";

/// `--force-exclude` for files named directly: the patterns, and each
/// directory's `.proserunnerignore`, read once.
#[derive(Default)]
struct Named {
    /// Directory → its `.proserunnerignore`.
    dirs: HashMap<PathBuf, Gitignore>,
}

impl Named {
    /// Whether the file at `path` (absolute) is left out.
    fn excluded(&mut self, path: &Path, filters: Filters<'_>) -> bool {
        filters.excludes(path) || self.skipped(path, filters.cwd)
    }

    /// Whether a `.proserunnerignore` keeps a walk from `root` out of the
    /// file `path`. Going down through what [`ctx::below`] gives, the
    /// first directory, or the file, that one ignores decides.
    fn skipped(&mut self, path: &Path, root: &Path) -> bool {
        let depth = ctx::below(path, root).components().count();
        let entries: Vec<&Path> = path.ancestors().take(depth).collect();
        entries
            .into_iter()
            .rev()
            .any(|entry| self.ignored(entry, /*is_dir=*/ entry != path))
    }

    /// Whether the `.proserunnerignore` files above `entry` ignore it. The
    /// nearest with an opinion decides, as in a walk.
    fn ignored(&mut self, entry: &Path, is_dir: bool) -> bool {
        let nearest = entry.ancestors().skip(1).find_map(|dir| {
            let ignores = self
                .dirs
                .entry(dir.to_path_buf())
                .or_insert_with(|| ignore_file(dir));
            verdict(ignores.matched(entry, is_dir))
        });
        nearest.unwrap_or(false)
    }
}

/// Whether `exclude`, or a `.proserunnerignore` that a walk from `root`
/// would read, leaves out the file at `path` (absolute).
#[must_use]
pub fn is_excluded(path: &Path, exclude: &Paths, root: &Path) -> bool {
    exclude.is_match(path) || Named::default().skipped(path, root)
}

/// A match as whether it ignores, or `None` for no opinion.
fn verdict<T>(found: Match<T>) -> Option<bool> {
    match found {
        Match::Ignore(_) => Some(true),
        Match::Whitelist(_) => Some(false),
        Match::None => None,
    }
}

/// The `.proserunnerignore` in `dir` as a matcher, empty when there's
/// none. A line that doesn't parse is skipped, as a walk skips it.
fn ignore_file(dir: &Path) -> Gitignore {
    let file = dir.join(IGNORE_FILE);
    let mut builder = GitignoreBuilder::new(dir);
    if file.is_file() {
        let _ = builder.add(file);
    }
    builder.build().unwrap_or_else(|_| Gitignore::empty())
}

/// A walker with proserunner's ignore files, which stays out of the
/// directories the patterns cover.
fn walker(dir: &Path, filters: Filters<'_>) -> WalkBuilder {
    let mut builder = WalkBuilder::new(dir);
    builder
        .add_custom_ignore_filename(IGNORE_FILE)
        .sort_by_file_path(Path::cmp);
    if let Some(exclude) = filters.exclude.filter(|e| !e.is_empty()) {
        let (exclude, cwd) = (exclude.clone(), filters.cwd.to_path_buf());
        builder.filter_entry(move |entry| {
            let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
            !(is_dir && exclude.covers(&ctx::absolute(&cwd, entry.path())))
        });
    }
    builder
}

fn walk_dir(dir: &Path, filters: Filters<'_>, walk: &mut Walking) -> Result<()> {
    // The directory named must be readable; what's under it is skipped
    // with a warning when it isn't.
    fs::read_dir(dir).map_err(|e| Error::io(dir, e))?;

    let mut found = 0;
    let mut only_named = BTreeSet::new();
    let mut unread = BTreeSet::new();
    for entry in walker(dir, filters).build() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                // A bad line in an ignore file skips only that line.
                let skipped = if e.is_partial() { "" } else { "; skipped" };
                walk.walk.skipped.push(format!("{e}{skipped}"));
                continue;
            }
        };
        let path = entry.path();
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let absolute = ctx::absolute(filters.cwd, path);
        let Some(format) = filters.format_found(&absolute) else {
            if let Some(ext) = path.extension() {
                let exts = match (filters.format)(&absolute) {
                    Some(_) => &mut only_named,
                    None => &mut unread,
                };
                exts.insert(format!(".{}", ext.to_string_lossy().to_lowercase()));
            }
            continue;
        };
        if filters.excludes(&absolute) {
            continue;
        }
        found += 1;
        let too_large = entry.metadata().is_ok_and(|m| m.len() > MAX_FILE_BYTES);
        if too_large {
            walk.walk
                .skipped
                .push(format!("{}: skipped, {}", path.display(), Error::TOO_LARGE));
            continue;
        }
        let input = Input::File {
            path: path.to_path_buf(),
            format,
            named: false,
        };
        walk.push(input, Some(absolute));
    }
    if found == 0 {
        walk.walk
            .skipped
            .push(nothing_to_check(dir, &only_named, &unread));
    }
    Ok(())
}

/// Why a directory named had nothing to check, naming the extensions of
/// the files in it that proserunner reads `only_named`, or else of those it
/// leaves `unread`, when there are some.
fn nothing_to_check(
    dir: &Path,
    only_named: &BTreeSet<String>,
    unread: &BTreeSet<String>,
) -> String {
    const SHOWN: usize = 5;
    if !only_named.is_empty() {
        let code: Vec<String> = only_named.iter().cloned().collect();
        return format!(
            "{}: no files to check; --comments checks the comments in {} files",
            dir.display(),
            english::and_list(&code)
        );
    }
    if unread.is_empty() {
        return format!("{}: no files to check", dir.display());
    }
    let mut exts: Vec<String> = unread.iter().take(SHOWN).cloned().collect();
    if unread.len() > SHOWN {
        exts.push(format!("{} more", unread.len() - SHOWN));
    }
    format!(
        "{}: no files to check; proserunner doesn't read {} files (config's [formats] can map an extension to a format it reads)",
        dir.display(),
        english::and_list(&exts)
    )
}

/// How a path is shown: relative to `cwd` when under it, `~/…` when under
/// `home`, otherwise as given. A leading `./` is dropped.
pub fn display(path: &Path, cwd: &Path, home: Option<&Path>) -> String {
    let shown = if path.is_absolute() {
        if let Ok(rel) = path.strip_prefix(cwd) {
            rel.display().to_string()
        } else if let Some(rel) = home.and_then(|h| path.strip_prefix(h).ok()) {
            format!("~/{}", rel.display())
        } else {
            path.display().to_string()
        }
    } else {
        path.display().to_string()
    };
    shown.strip_prefix("./").map(str::to_owned).unwrap_or(shown)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::slice;

    use super::*;
    use crate::ctx::Ctx;

    /// `patterns`, as `--exclude` gives them in `cwd`.
    fn excluding(cwd: &Path, patterns: &[&str]) -> Paths {
        let ctx = Ctx::new(cwd.to_path_buf(), None, None, true);
        let patterns: Vec<String> = patterns.iter().map(|&p| p.to_owned()).collect();
        Paths::default().and(&ctx, &patterns, "--exclude").unwrap()
    }

    /// A Markdown file, found by a walk or `named`.
    fn markdown(path: PathBuf, named: bool) -> Input {
        Input::File {
            path,
            format: Format::Markdown,
            named,
        }
    }

    #[test]
    fn walks_sorted_supported_files_with_ignores() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("drafts")).unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("b.md"), "b").unwrap();
        fs::write(root.join("A.MD"), "a").unwrap();
        fs::write(root.join("code.rs"), "x").unwrap();
        fs::write(root.join("drafts/d.md"), "d").unwrap();
        fs::write(root.join("sub/x.backup.md"), "x").unwrap();
        fs::write(root.join("sub/c.txt"), "c").unwrap();
        fs::write(root.join(".proserunnerignore"), "drafts/\n").unwrap();

        fs::write(root.join("sub/skip.md"), "s").unwrap();
        let exclude = excluding(root, &["*.backup.md", "sub/skip.md"]);
        let mut filters = Filters::new(root, &Format::of);
        filters.exclude = Some(&exclude);
        let walk = inputs(&[root.to_path_buf()], filters).unwrap();
        let names: Vec<_> = walk
            .inputs
            .iter()
            .map(|i| match i {
                Input::File { path, .. } => path.strip_prefix(root).unwrap().display().to_string(),
                Input::Stdin => "-".into(),
            })
            .collect();
        assert_eq!(names, ["A.MD", "b.md", "sub/c.txt"]);
    }

    #[test]
    fn inputs_come_once_each_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("a.md"), "a").unwrap();
        fs::write(root.join("b.md"), "b").unwrap();
        let filters = Filters::new(root, &Format::of);
        let (a, b) = (root.join("a.md"), root.join("b.md"));
        let paths = [
            b.clone(),
            PathBuf::from(STDIN),
            root.to_path_buf(),
            b.clone(),
            PathBuf::from(STDIN),
        ];
        let walk = inputs(&paths, filters).unwrap();
        assert_eq!(
            walk.inputs,
            [markdown(b, true), Input::Stdin, markdown(a, false),]
        );
    }

    #[test]
    fn named_files_must_be_supported() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x.tex");
        fs::write(&file, "x").unwrap();
        let filters = Filters::new(dir.path(), &Format::of);
        assert!(matches!(
            inputs(&[file], filters),
            Err(Error::Unsupported(_))
        ));
        let missing = dir.path().join("missing.md");
        assert!(matches!(
            inputs(&[missing], filters),
            Err(Error::NotFound(_))
        ));
    }

    #[test]
    fn forced_excludes_apply_to_named_files() {
        let dir = tree(&[
            (".proserunnerignore", "drafts/\n"),
            ("a.md", "x"),
            ("b.backup.md", "x"),
            ("c.md", "x"),
            ("drafts/d.md", "x"),
        ]);
        let root = dir.path();
        let all = ["a.md", "b.backup.md", "c.md", "drafts/d.md"];
        let named = all.map(|n| root.join(n));
        let exclude = excluding(root, &["*.backup.md", "c.md"]);
        let names = |force: bool| {
            let mut filters = Filters::new(root, &Format::of);
            filters.exclude = Some(&exclude);
            filters.force = force;
            found(filters, &named)
        };
        assert_eq!(names(false), all);
        assert_eq!(names(true), ["a.md"]);
    }

    /// Writes `files`, each a path and its text, under a new directory.
    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }

    /// The files `inputs` gives for `paths`: relative to `filters.cwd`,
    /// slashed and sorted.
    fn found(filters: Filters<'_>, paths: &[PathBuf]) -> Vec<String> {
        let walk = inputs(paths, filters).unwrap();
        let mut names: Vec<String> = walk
            .inputs
            .iter()
            .filter_map(|i| match i {
                Input::File { path, .. } => {
                    Some(ctx::slashed(path.strip_prefix(filters.cwd).ok()?))
                }
                Input::Stdin => None,
            })
            .collect();
        names.sort();
        names
    }

    /// Naming each file with `force` keeps exactly the ones a walk finds.
    #[test]
    fn forced_excludes_take_the_nearest_ignore_file_as_a_walk_does() {
        let names = [
            "sub/ok.draft.md",
            "sub/other.draft.md",
            "old/kept.md",
            "a.md",
        ];
        let dir = tree(&[
            (".proserunnerignore", "*.draft.md\nold/\n"),
            ("sub/.proserunnerignore", "!ok.draft.md\n"),
            ("sub/ok.draft.md", "x"),
            ("sub/other.draft.md", "x"),
            // A nearer file can't bring back what's in an ignored directory.
            ("old/.proserunnerignore", "!kept.md\n"),
            ("old/kept.md", "x"),
            ("a.md", "x"),
        ]);
        let root = dir.path();
        let mut filters = Filters::new(root, &Format::of);
        let walked = found(filters, &[root.to_path_buf()]);
        assert_eq!(walked, ["a.md", "sub/ok.draft.md"]);
        filters.force = true;
        assert_eq!(found(filters, &names.map(|n| root.join(n))), walked);
    }

    /// Whichever directory a walk starts in, a pattern leaves out the same
    /// files as it does when each is named with `force`.
    #[test]
    fn a_pattern_excludes_the_same_files_walked_or_named() {
        let names = ["docs/a.md", "docs/drafts/x.md", "docs/drafts/y.md", "z.md"];
        let dir = tree(&names.map(|n| (n, "x")));
        let root = dir.path();
        let patterns: [(&[&str], &[&str]); 6] = [
            (&["drafts/x.md"], &names),
            (
                &["docs/drafts/x.md"],
                &["docs/a.md", "docs/drafts/y.md", "z.md"],
            ),
            (&["docs/drafts/"], &["docs/a.md", "z.md"]),
            (&["drafts/"], &["docs/a.md", "z.md"]),
            (&["docs"], &["z.md"]),
            (&["x.md", "/z.md"], &["docs/a.md", "docs/drafts/y.md"]),
        ];
        for (patterns, kept) in patterns {
            let exclude = excluding(root, patterns);
            let mut filters = Filters::new(root, &Format::of);
            filters.exclude = Some(&exclude);
            assert_eq!(found(filters, &[root.to_path_buf()]), kept, "{patterns:?}");
            let docs: Vec<&str> = kept
                .iter()
                .copied()
                .filter(|n| n.starts_with("docs/"))
                .collect();
            assert_eq!(found(filters, &[root.join("docs")]), docs, "{patterns:?}");
            filters.force = true;
            assert_eq!(
                found(filters, &names.map(|n| root.join(n))),
                kept,
                "{patterns:?}"
            );
        }
    }

    /// A walk skips hidden files and what the ignore files of git and
    /// other tools list, and those files can bring a hidden file back.
    /// `force` reads none of them, so it keeps every file named.
    #[test]
    fn forced_excludes_leave_hidden_files_and_other_tools_ignore_files_to_a_walk() {
        let names = [".b.md", ".github/pr.md", "a.md", "git.md", "tool.md"];
        let dir = tree(&[
            (".gitignore", "git.md\n!.github/\n"),
            (".ignore", "tool.md\n"),
            (".b.md", "x"),
            (".github/pr.md", "x"),
            ("a.md", "x"),
            ("git.md", "x"),
            ("tool.md", "x"),
        ]);
        let root = dir.path();
        fs::create_dir_all(root.join(".git")).unwrap();
        let mut filters = Filters::new(root, &Format::of);
        assert_eq!(
            found(filters, &[root.to_path_buf()]),
            [".github/pr.md", "a.md"]
        );
        filters.force = true;
        assert_eq!(found(filters, &names.map(|n| root.join(n))), names);
    }

    #[test]
    fn a_file_named_two_ways_comes_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/a.md"), "a").unwrap();
        let paths = [
            root.join("sub/.."),
            root.join("sub/a.md"),
            root.join("sub/../sub/a.md"),
        ];
        let walk = inputs(&paths, Filters::new(root, &Format::of)).unwrap();
        // The walk found it first, and naming it still counts.
        assert_eq!(walk.inputs, [markdown(root.join("sub/../sub/a.md"), true)]);
    }

    #[test]
    fn forced_excludes_take_files_outside_the_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cwd = root.join("cwd");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(root.join("other/b")).unwrap();
        let names = ["other/a.md", "other/a.bak.md", "other/b/c.md"];
        for name in names {
            fs::write(root.join(name), "x").unwrap();
        }
        // `/other/a.md` is anchored to the working directory, so it doesn't
        // reach outside it; the others match at any depth.
        let exclude = excluding(&cwd, &["*.bak.md", "b/", "/other/a.md"]);
        let mut filters = Filters::new(&cwd, &Format::of);
        filters.exclude = Some(&exclude);
        filters.force = true;
        let named = names.map(|n| cwd.join("..").join(n));
        let walk = inputs(&named, filters).unwrap();
        assert_eq!(walk.inputs, [markdown(cwd.join("../other/a.md"), true)]);

        let stdin_name = cwd.join("../other/a.bak.md");
        filters.stdin_name = Some(&stdin_name);
        let walk = inputs(&[PathBuf::from(STDIN)], filters).unwrap();
        assert!(walk.inputs.is_empty(), "{:?}", walk.inputs);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_directories_under_one_named_are_skipped() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let locked = root.join("locked");
        fs::create_dir_all(&locked).unwrap();
        fs::write(root.join("a.md"), "a").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads it anyway, so there's nothing to test.
        let readable = fs::read_dir(&locked).is_ok();
        let walked = inputs(&[root.to_path_buf()], Filters::new(root, &Format::of));
        let named = inputs(slice::from_ref(&locked), Filters::new(root, &Format::of));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if readable {
            return;
        }
        let walked = walked.unwrap();
        assert_eq!(walked.inputs.len(), 1, "{:?}", walked.inputs);
        assert_eq!(walked.skipped.len(), 1, "{:?}", walked.skipped);
        assert!(walked.skipped[0].contains("locked"), "{:?}", walked.skipped);
        assert!(
            walked.skipped[0].ends_with("; skipped"),
            "{:?}",
            walked.skipped
        );
        assert!(matches!(named, Err(Error::Io { .. })), "{named:?}");
    }

    #[test]
    fn the_format_lookup_chooses_what_a_walk_finds() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["a.mdx", "b.md", "c.rs"] {
            fs::write(root.join(name), "x").unwrap();
        }
        let mdx = |p: &Path| match p.extension() {
            Some(e) if e == "mdx" => Some(Format::Markdown),
            _ => Format::of(p),
        };
        let filters = Filters::new(root, &mdx);
        let walk = inputs(&[root.to_path_buf()], filters).unwrap();
        assert_eq!(
            walk.inputs,
            [
                markdown(root.join("a.mdx"), false),
                markdown(root.join("b.md"), false)
            ]
        );
        let named = inputs(&[root.join("a.mdx"), root.join("c.rs")], filters).unwrap();
        assert_eq!(named.inputs.len(), 2);
        let mut with_code = Filters::new(root, &mdx);
        with_code.found = Some(&mdx);
        let walk = inputs(&[root.to_path_buf()], with_code).unwrap();
        assert_eq!(walk.inputs.len(), 3);
    }

    #[test]
    fn a_directory_of_source_code_names_the_flag() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("a.rs"), "x").unwrap();
        fs::write(root.join("b.tex"), "x").unwrap();
        let walk = inputs(&[root.to_path_buf()], Filters::new(root, &Format::of)).unwrap();
        assert!(walk.inputs.is_empty());
        assert!(
            walk.skipped[0].ends_with("--comments checks the comments in .rs files"),
            "{:?}",
            walk.skipped
        );
    }

    #[test]
    fn forced_excludes_apply_to_the_stdin_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".proserunnerignore"), "drafts/\n").unwrap();
        let stdin = |name: &str, force: bool| {
            let name = root.join(name);
            let mut filters = Filters::new(root, &Format::of);
            filters.force = force;
            filters.stdin_name = Some(&name);
            inputs(&[PathBuf::from(STDIN)], filters).unwrap().inputs
        };
        assert_eq!(stdin("drafts/new.md", true), []);
        assert_eq!(stdin("drafts/new.md", false), [Input::Stdin]);
        assert_eq!(stdin("docs/new.md", true), [Input::Stdin]);
    }

    #[test]
    fn display_paths() {
        let cwd = Path::new("/work/proj");
        let home = Some(Path::new("/home/me"));
        assert_eq!(display(Path::new("./docs/a.md"), cwd, home), "docs/a.md");
        assert_eq!(display(Path::new("/work/proj/a.md"), cwd, home), "a.md");
        assert_eq!(
            display(Path::new("/home/me/notes/a.md"), cwd, home),
            "~/notes/a.md"
        );
        assert_eq!(display(Path::new("/etc/a.md"), cwd, home), "/etc/a.md");
    }
}
