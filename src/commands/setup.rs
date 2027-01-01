//! Loads what a command needs with `workspace`, and prints what loading
//! has to say: that 0.8 settings wait to be converted, and warnings about
//! rule files.

use std::path::{Path, PathBuf};

use proserunner::Result;
use proserunner::ctx::Ctx;
use proserunner::migrate;
use proserunner::workspace::{Settings, UseIgnores, Workspace};

use super::console;

/// Warns when the user config directory or `project` still has 0.8
/// settings, which no command but `migrate` reads.
pub(crate) fn hint_at_08_settings(ctx: &Ctx, project: Option<&Path>) {
    if let Some(hint) = migrate::config::pending_hint(ctx, project) {
        console::warn(&hint);
    }
}

/// The project and its config, for a command that needs no rules.
pub(crate) fn settings(
    ctx: &Ctx,
    project: Option<PathBuf>,
    config_file: Option<&Path>,
) -> Result<Settings> {
    hint_at_08_settings(ctx, project.as_deref());
    Settings::load(ctx, project, config_file)
}

/// What a command that checks needs.
pub(crate) fn workspace(
    ctx: &Ctx,
    project: Option<PathBuf>,
    config_file: Option<&Path>,
    ignores: UseIgnores,
) -> Result<Workspace> {
    hint_at_08_settings(ctx, project.as_deref());
    let workspace = Workspace::load(ctx, project, config_file, ignores)?;
    for w in &workspace.warnings {
        console::warn(&w.to_string());
    }
    Ok(workspace)
}
