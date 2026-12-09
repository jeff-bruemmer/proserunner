//! A settings directory: the lock that serializes writes to it, and the
//! atomic write itself.

use std::path::Path;

use crate::ctx::{Ctx, ListScope};
use crate::error::Result;
use crate::fsutil;

/// The lock file that serializes writes to a scope's settings.
const LOCK: &str = ".lock";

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

/// Writes `contents` to the settings file at `path`, whole or not at all.
pub(crate) fn write(path: &Path, contents: &str) -> Result<()> {
    fsutil::write_atomic(path, contents)
}
