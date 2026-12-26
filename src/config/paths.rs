//! Path patterns: gitignore's rules, for the files a setting names. Config
//! `exclude`, `[formats]` and `[[overrides]]` use them, and so does
//! `--exclude`.

use std::path::{Path, PathBuf};

use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};

use super::Sourced;
use crate::ctx::{self, Ctx};
use crate::error::{self, Error};

/// Path patterns as written, and compiled (each against its own base) to
/// match absolute paths.
#[derive(Debug, Clone, Default)]
pub struct Paths {
    written: Vec<Sourced<String>>,
    /// In the order `set` numbers them.
    globs: Vec<PathGlob>,
    set: GlobSet,
    /// Each [`PathGlob::below`] there is, once, so a path is only tried
    /// in the forms some glob takes.
    roots: Vec<Option<PathBuf>>,
}

/// A glob that a pattern stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PathGlob {
    glob: Glob,
    /// For a pattern that matches at any depth, the directory it matches
    /// below. Its glob is relative, and matches the part of a path that
    /// [`ctx::below`] gives.
    below: Option<PathBuf>,
    /// Whether it matches only directories, as `drafts/` does.
    dir_only: bool,
}

impl Paths {
    /// Compiles `written`, each pattern anchored to `base`, or matching at
    /// any depth below `within`, as [`compile`] says.
    pub(super) fn try_new(
        ctx: &Ctx,
        base: &Path,
        within: &Path,
        written: Vec<Sourced<String>>,
    ) -> Result<Paths, String> {
        let mut globs = Vec::new();
        for p in &written {
            globs.extend(compile(ctx, base, within, &p.value)?);
        }
        Paths::from_globs(written, globs)
    }

    /// The patterns `written`, which `globs` stand for.
    fn from_globs(written: Vec<Sourced<String>>, globs: Vec<PathGlob>) -> Result<Paths, String> {
        let mut set = GlobSetBuilder::new();
        for g in &globs {
            set.add(g.glob.clone());
        }
        Ok(Paths {
            set: set.build().map_err(|e| e.to_string())?,
            roots: roots(&globs),
            written,
            globs,
        })
    }

    /// These patterns, and `more` that a command line gives as `origin`,
    /// relative to the working directory. Blank ones are left out. One that
    /// doesn't compile is an [`Error::Usage`] that names `origin`.
    pub fn and(&self, ctx: &Ctx, more: &[String], origin: &str) -> error::Result<Paths> {
        let written: Vec<Sourced<String>> = more
            .iter()
            .filter(|p| !p.trim().is_empty())
            .map(|p| Sourced::new(p.clone(), origin))
            .collect();
        let mut all = self.clone();
        if !written.is_empty() {
            Paths::try_new(ctx, &ctx.cwd, &ctx.cwd, written)
                .and_then(|more| all.extend(more))
                .map_err(|m| Error::Usage(format!("{origin}: {m}")))?;
        }
        Ok(all)
    }

    /// The patterns as written, with where each was.
    pub fn written(&self) -> &[Sourced<String>] {
        &self.written
    }

    /// True when there are no patterns.
    pub fn is_empty(&self) -> bool {
        self.globs.is_empty()
    }

    /// Whether a pattern matches the file at `path` (absolute).
    pub fn is_match(&self, path: &Path) -> bool {
        self.any(path, |g| !g.dir_only)
    }

    /// Whether a pattern matches the directory at `path` (absolute), and
    /// so every file under it. A walk can skip such a directory.
    pub fn covers(&self, path: &Path) -> bool {
        self.any(path, |_| true)
    }

    /// Whether these match the same files as `other`.
    pub(super) fn same_files(&self, other: &Paths) -> bool {
        self.globs == other.globs
    }

    /// Whether a glob that `counts` matches `path`.
    fn any(&self, path: &Path, counts: impl Fn(&PathGlob) -> bool) -> bool {
        let mut found = Vec::new();
        self.roots.iter().any(|root| {
            let candidate = root.as_deref().map_or(path, |r| ctx::below(path, r));
            self.set.matches_into(candidate, &mut found);
            found
                .iter()
                .filter_map(|&i| self.globs.get(i))
                .any(|g| g.below == *root && counts(g))
        })
    }

    /// Adds `more` after these patterns.
    pub(super) fn extend(&mut self, more: Paths) -> Result<(), String> {
        // Compiling a set is most of the cost, and `more` has its own.
        *self = if self.is_empty() {
            more
        } else {
            Paths::from_globs(
                [self.written.as_slice(), &more.written].concat(),
                [self.globs.as_slice(), &more.globs].concat(),
            )?
        };
        Ok(())
    }
}

/// Each directory `globs` match below, or `None` for the absolute ones.
fn roots(globs: &[PathGlob]) -> Vec<Option<PathBuf>> {
    let mut roots: Vec<Option<PathBuf>> = Vec::new();
    for g in globs {
        if !roots.contains(&g.below) {
            roots.push(g.below.clone());
        }
    }
    roots
}

/// The globs a gitignore-style pattern stands for: one for what it names,
/// and one for everything under a directory it names. A pattern with a `/`
/// is anchored to `base`, so its globs are absolute. One without, or with
/// only a leading `**/`, matches at any depth below `within`, as a
/// `.gitignore`'s patterns match only below its directory, never a
/// directory a whole run is inside.
fn compile(ctx: &Ctx, base: &Path, within: &Path, pattern: &str) -> Result<[PathGlob; 2], String> {
    let p = pattern.trim();
    if p.is_empty() {
        return Err("path patterns can't be empty".into());
    }
    if p.starts_with('!') {
        return Err(format!("`{p}`: negated patterns aren't supported"));
    }
    let (p, dir_only) = match p.strip_suffix('/') {
        Some(stripped) => (stripped, true),
        None => (p, false),
    };
    if p.trim_matches('/').is_empty() {
        return Err(format!("`{pattern}` names no file or directory"));
    }
    // A leading `**/` is any depth, as no `/` is.
    let p = match p.trim_start_matches("**/") {
        name if name.contains('/') => p,
        name => name,
    };
    let escaped = |dir: &Path| {
        let text = globset::escape(&dir.display().to_string());
        text.trim_end_matches('/').to_owned()
    };
    let (named, below) = if let Some(rest) = p.strip_prefix("~/") {
        let home = ctx
            .home
            .as_deref()
            .ok_or_else(|| format!("`{pattern}`: `~/` needs HOME to be set"))?;
        (format!("{}/{rest}", escaped(home)), None)
    } else if p.contains('/') {
        // Leading `../` climbs from the base, since matching compares
        // paths with `..` already resolved.
        let mut base = base.to_path_buf();
        let mut rest = p.trim_start_matches("./").trim_start_matches('/');
        while let Some(up) = rest.strip_prefix("../") {
            base.pop();
            rest = up;
        }
        (format!("{}/{rest}", escaped(&base)), None)
    } else {
        (format!("**/{p}"), Some(within.to_path_buf()))
    };
    let glob = |text: &str| {
        GlobBuilder::new(text)
            .literal_separator(true)
            .build()
            .map_err(|e| format!("`{pattern}`: {e}"))
    };
    Ok([
        PathGlob {
            glob: glob(&named)?,
            below: below.clone(),
            dir_only,
        },
        PathGlob {
            glob: glob(&format!("{named}/**"))?,
            below,
            dir_only: false,
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Ctx {
        Ctx::new("/work/proj".into(), Some("/home/me".into()), None, false)
    }

    #[test]
    fn path_patterns_follow_gitignore() {
        let c = ctx();
        let base = Path::new("/work/proj");
        let written = |p: &str| vec![Sourced::built_in(p.to_owned())];
        let set = |p: &str| Paths::try_new(&c, base, base, written(p)).unwrap();
        let any_depth = set("*.draft.md");
        assert!(any_depth.is_match(Path::new("/work/proj/a.draft.md")));
        assert!(any_depth.is_match(Path::new("/work/proj/deep/b.draft.md")));
        assert!(any_depth.is_match(Path::new("/elsewhere/deep/b.draft.md")));
        assert!(!any_depth.is_match(Path::new("/work/proj/a.md")));

        let dir = set("drafts/");
        assert!(dir.is_match(Path::new("/work/proj/docs/drafts/a.md")));
        assert!(!dir.is_match(Path::new("/work/proj/drafts.md")));
        for same in ["drafts/", "**/drafts/"] {
            assert!(set(same).is_match(Path::new("/elsewhere/drafts/a.md")));
            assert!(set(same).same_files(&dir), "{same}");
        }
        assert!(!set("**/docs/legal").same_files(&set("docs/legal")));
        for nothing in ["/", "//"] {
            let e = Paths::try_new(&c, base, base, written(nothing)).unwrap_err();
            assert!(e.contains("names no file"), "{e}");
        }
        // Only directories below the project root count, or for a file
        // outside it, those below the directory they share.
        let above = set("work/");
        assert!(!above.is_match(Path::new("/work/proj/docs/a.md")));
        assert!(above.is_match(Path::new("/work/proj/work/a.md")));
        assert!(!above.is_match(Path::new("/work/other/a.md")));
        assert!(above.is_match(Path::new("/elsewhere/work/a.md")));
        // Nor do the directories `within` is in.
        let novel = Path::new("/x/drafts/novel");
        let drafts = Paths::try_new(&c, base, novel, written("drafts")).unwrap();
        assert!(!drafts.is_match(Path::new("/x/drafts/novel/a.md")));
        assert!(!drafts.is_match(Path::new("/x/drafts/other/a.md")));
        assert!(drafts.is_match(Path::new("/x/drafts/novel/drafts/a.md")));

        let anchored = set("docs/legal");
        assert!(anchored.is_match(Path::new("/work/proj/docs/legal/a.md")));
        assert!(!anchored.is_match(Path::new("/work/proj/sub/docs/legal/a.md")));

        let star = set("/docs/*.md");
        assert!(star.is_match(Path::new("/work/proj/docs/a.md")));
        assert!(!star.is_match(Path::new("/work/proj/docs/sub/a.md")));

        assert!(set("~/notes/**").is_match(Path::new("/home/me/notes/x/a.md")));
        assert!(set("../shared/*.md").is_match(Path::new("/work/shared/a.md")));
        assert!(!set("../shared/*.md").is_match(Path::new("/work/proj/shared/a.md")));
        assert!(!Paths::default().is_match(Path::new("/a.md")));
    }

    /// A directory is covered exactly when any file under it matches.
    #[test]
    fn a_covered_directory_holds_only_matches() {
        let c = ctx();
        let covers = |pattern: &str, dir: &str| {
            let paths = Paths::default()
                .and(&c, &[pattern.to_owned()], "p")
                .unwrap();
            let dir = Path::new(dir);
            let covered = paths.covers(dir);
            assert_eq!(covered, paths.is_match(&dir.join("any/file")), "{pattern}");
            covered
        };
        assert!(covers("drafts/", "/work/proj/docs/drafts"));
        assert!(covers("drafts", "/work/proj/drafts/deep"));
        assert!(covers("docs/drafts/", "/work/proj/docs/drafts"));
        assert!(!covers("docs/drafts/", "/work/proj/docs"));
        assert!(!covers("*.md", "/work/proj/docs"));
        assert!(!covers("drafts/a.md", "/work/proj/drafts"));
        // Never a directory the run is in.
        assert!(!covers("proj/", "/work/proj"));
    }

    #[test]
    fn a_command_lines_patterns_are_relative_to_the_working_directory() {
        let c = ctx();
        let config = Paths::try_new(
            &c,
            Path::new("/shared"),
            &c.cwd,
            vec![Sourced::built_in("docs/a.md".to_owned())],
        )
        .unwrap();
        let more = ["docs/b.md".to_owned(), " ".to_owned()];
        let both = config.and(&c, &more, "--exclude").unwrap();
        assert!(both.is_match(Path::new("/shared/docs/a.md")));
        assert!(both.is_match(Path::new("/work/proj/docs/b.md")));
        assert!(!both.is_match(Path::new("/shared/docs/b.md")));
        assert_eq!(both.written().len(), 2);
        let e = config
            .and(&c, &["!a.md".to_owned()], "--exclude")
            .unwrap_err()
            .to_string();
        assert!(e.starts_with("--exclude: ") && e.contains("negated"), "{e}");
    }
}
