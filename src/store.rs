//! A scope's settings files, written safely: one writer at a time, whole
//! or not at all, never beside 0.8 settings that wait to convert, and
//! never as a file that no run could read.

use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use crate::ctx::{Ctx, ListScope};
use crate::error::{Error, Mistake, Result};
use crate::fsutil;
use crate::migrate;

/// The lock file that serializes writes to a scope's settings.
const LOCK: &str = ".lock";

/// One kind of settings file.
#[derive(Debug)]
pub(crate) struct Kind {
    /// Its name in a scope's directory.
    pub name: &'static str,
    /// What a new one starts as.
    pub new: &'static str,
    /// Whether a run could read this text. The mistake is a message for
    /// [`Error::config`].
    pub check: fn(&str) -> Result<(), Mistake>,
}

impl Kind {
    fn checked(&self, text: &str, origin: &str) -> Result<()> {
        (self.check)(text).map_err(|m| Error::config(origin, m))
    }
}

/// Waits for the lock that serializes writes to `scope`'s settings. It's
/// in the global config directory, so a project gets no lock file, unless
/// that directory can't be written (a read-only home): then a project's
/// writes lock in its own.
pub(crate) fn lock(ctx: &Ctx, scope: &ListScope) -> Result<fsutil::Lock> {
    let own = || fsutil::lock(&scope.dir(ctx)?.join(LOCK));
    match (scope, &ctx.config_dir) {
        (ListScope::Project(_), Some(dir)) => fsutil::lock(&dir.join(LOCK)).or_else(|_| own()),
        _ => own(),
    }
}

/// Runs `change` on the text of `scope`'s file while holding the lock,
/// then writes the text it returns, if any. `change` also takes the path
/// as shown, for its errors. A file that doesn't exist yet starts as
/// [`Kind::new`]; one that doesn't read, before or after, is an error and
/// is never written.
pub(crate) fn edit<T>(
    ctx: &Ctx,
    scope: &ListScope,
    kind: &Kind,
    change: impl FnOnce(&str, &str) -> Result<(T, Option<String>)>,
) -> Result<T> {
    let path = scope.dir(ctx)?.join(kind.name);
    let origin = ctx.display(&path);
    migrate::config::require_converted(ctx, scope)?;
    let _lock = lock(ctx, scope)?;
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => kind.new.to_owned(),
        Err(e) => return Err(Error::io(&path, e)),
    };
    kind.checked(&text, &origin)?;
    let (out, edited) = change(&text, &origin)?;
    if let Some(edited) = edited {
        kind.checked(&edited, &origin)?;
        fsutil::write_atomic(&path, &edited)?;
    }
    Ok(out)
}

/// Makes `dirs` in `scope`'s directory, then writes `text` as its file,
/// which must not exist yet, and returns the file's path. The file is last,
/// so a failure leaves none, and the caller can try again.
pub(crate) fn create(
    ctx: &Ctx,
    scope: &ListScope,
    kind: &Kind,
    dirs: &[&str],
    text: &str,
) -> Result<PathBuf> {
    let scope_dir = scope.dir(ctx)?;
    let path = scope_dir.join(kind.name);
    let absent = || {
        if path.exists() {
            Err(Error::Usage(format!(
                "{} already exists",
                ctx.display(&path)
            )))
        } else {
            Ok(())
        }
    };
    absent()?;
    migrate::config::require_converted(ctx, scope)?;
    let _lock = lock(ctx, scope)?;
    // Another run may have made it while this one waited.
    absent()?;
    kind.checked(text, &ctx.display(&path))?;
    for dir in dirs.iter().map(|d| scope_dir.join(d)) {
        fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
    }
    fsutil::write_atomic(&path, text)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::thread;

    use super::*;

    const KIND: Kind = Kind {
        name: "a.toml",
        new: "new",
        check: |text| {
            if text.contains("broken") {
                Err("it's broken".into())
            } else {
                Ok(())
            }
        },
    };

    fn ctx(root: &Path) -> Ctx {
        Ctx::new(root.to_path_buf(), Some(root.join("home")), None, true)
    }

    fn append(ctx: &Ctx, more: &str) -> Result<()> {
        edit(ctx, &ListScope::Global, &KIND, |text, _| {
            Ok(((), Some(format!("{text} {more}"))))
        })
    }

    #[test]
    fn a_file_that_doesnt_read_before_or_after_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let path = ListScope::Global.dir(&ctx).unwrap().join(KIND.name);
        let e = append(&ctx, "broken").unwrap_err();
        assert!(e.to_string().ends_with("a.toml: it's broken"), "{e}");
        assert!(!path.exists());

        append(&ctx, "one").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new one");
        // No text back means no write.
        edit(&ctx, &ListScope::Global, &KIND, |_, _| Ok(((), None))).unwrap();
        fs::write(&path, "broken").unwrap();
        assert!(append(&ctx, "two").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "broken");
    }

    #[test]
    fn a_new_file_is_created_once() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let create = |text| create(&ctx, &ListScope::Global, &KIND, &[], text);
        assert!(create("broken").is_err());
        // Of many at once, one makes the file and the rest leave it alone.
        let made = thread::scope(|s| {
            let runs: Vec<_> = (0..8).map(|_| s.spawn(|| create("mine").is_ok())).collect();
            runs.into_iter()
                .map(|r| r.join().unwrap())
                .filter(|&ok| ok)
                .count()
        });
        assert_eq!(made, 1);
        let e = create("again").unwrap_err();
        assert!(e.to_string().ends_with("a.toml already exists"), "{e}");
    }
}
