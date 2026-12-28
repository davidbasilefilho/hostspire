//! `hostspire run`: record in this terminal until Ctrl+C, without installing the service.
//!
//! It is the service itself, run in the foreground, so the database, the instance lock and the
//! way to stop are the same. It shares the lock, so it never records twice at once.

use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::output::{self, Output};
use crate::daemon;
use crate::exit::Exit;

/// Runs the service in this process and returns how it ended.
///
/// # Errors
///
/// [`CliError::Usage`] with `--json`, which has no result to print for a command that runs until
/// it is stopped, and [`CliError::Config`] when the configuration cannot be used.
pub fn run(ctx: &Context, out: &Output) -> Result<Exit, CliError> {
    if out.json() {
        return Err(CliError::usage(
            "`run` has no result to print as JSON",
            "run it without --json, or read what it recorded with `hostspire status --json`",
        ));
    }
    let config = ctx.config()?;
    output::note("Recording in this terminal. Press Ctrl+C to stop.");
    let exit = daemon::run(ctx.paths.clone(), config);
    if exit == Exit::AlreadyRunning {
        output::note(
            "Another hostspire is already recording; `hostspire status` shows what it does.",
        );
    }
    Ok(exit)
}
