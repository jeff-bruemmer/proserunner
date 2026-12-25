//! `migrate`: converts proserunner 0.8's settings and check files, on
//! request.

use proserunner::ctx::Ctx;
use proserunner::english;
use proserunner::{Result, migrate};

use super::{EXIT_OK, console};
use crate::cli::MigrateCommand;

pub(crate) fn migrate_command(ctx: &Ctx, command: Option<&MigrateCommand>) -> Result<u8> {
    match command {
        None => {
            let notes = migrate::config::convert(ctx, ctx.project().as_deref())?;
            if notes.is_empty() {
                console::status(ctx, "No proserunner 0.8 settings to convert here.");
            }
            for note in &notes {
                console::status(ctx, note);
            }
        }
        Some(MigrateCommand::Rules { src, dst }) => {
            let written = migrate::checks::convert_dir(src, dst)?;
            console::stdout(|out| written.iter().try_for_each(|path| writeln!(out, "{path}")))?;
            console::status(
                ctx,
                &format!("Converted {}.", english::count(written.len(), "check")),
            );
        }
    }
    Ok(EXIT_OK)
}
