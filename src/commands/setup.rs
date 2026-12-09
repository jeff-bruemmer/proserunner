//! Loads what a command needs with `workspace`, and prints what loading
//! has to say: migration notes, and warnings about rule files.

use std::path::{Path, PathBuf};

use proserunner::Result;
use proserunner::ctx::Ctx;
use proserunner::workspace::{self, Settings, UseIgnores, Workspace};

use super::console;

/// Converts any 0.8 settings in the user config directory and `project`,
/// for a command that reads no config.
pub(crate) fn migrate(ctx: &Ctx, project: Option<PathBuf>) -> Result<Option<PathBuf>> {
    notes(ctx, &workspace::migrate(ctx, project.as_deref())?);
    Ok(project)
}

/// The project and its config, for a command that needs no rules.
pub(crate) fn settings(
    ctx: &Ctx,
    project: Option<PathBuf>,
    config_file: Option<&Path>,
) -> Result<Settings> {
    let settings = Settings::load(ctx, project, config_file)?;
    notes(ctx, &settings.notes);
    Ok(settings)
}

/// What a command that checks needs.
pub(crate) fn workspace(
    ctx: &Ctx,
    project: Option<PathBuf>,
    config_file: Option<&Path>,
    ignores: UseIgnores,
) -> Result<Workspace> {
    let workspace = Workspace::load(ctx, project, config_file, ignores)?;
    notes(ctx, &workspace.settings.notes);
    for w in &workspace.warnings {
        console::warn(w);
    }
    Ok(workspace)
}

fn notes(ctx: &Ctx, notes: &[String]) {
    for note in notes {
        console::status(ctx, note);
    }
}
