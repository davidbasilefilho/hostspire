//! The command line of hostspire: every command, the one envelope that `--json` prints, and the
//! exit codes.
//!
//! The result of a command goes to standard output, as text for a person or as one JSON envelope.
//! Notes, next steps and errors go to standard error, so a pipe or a script receives the result
//! alone. Every command reads the database while the service writes, and says so when the service
//! is not running. Only the commands that are named for it install, publish or delete anything.
//!
//! Exit codes: 0 done (a reader that closes the pipe early is not a failure), 1 failed, 2 the
//! command line is wrong, 3 the configuration cannot be used, 4 another service holds the lock,
//! 5 the database cannot be used.

mod args;
mod commands;
mod context;
mod error;
mod history;
mod machine;
mod output;
mod period;
mod program;

use std::process::ExitCode;

use clap::Parser;
use time::OffsetDateTime;

use self::args::{Cli, Command};
use self::context::Context;
use self::error::CliError;
use self::output::{Clock, Output, Style};
use crate::exit::Exit;
use crate::logging;
use crate::paths::Paths;

/// Runs the command that the arguments of this process name, and returns how it ended.
pub fn main() -> ExitCode {
    // Before any thread starts: on Linux and macOS the system cannot give the time zone after.
    let clock = Clock::detect();
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => return output::arguments(&error).into(),
    };
    logging::init_cli(cli.verbose);
    // A script that asked for JSON never receives colour or glyphs, whatever the terminal says.
    let style = if cli.json {
        Style::plain()
    } else {
        Style::detect(cli.color, cli.ascii)
    };
    let mut out = Output::new(style, clock, cli.json);
    let outcome = Paths::for_user()
        .map_err(CliError::from)
        .map(|paths| Context {
            paths,
            now: OffsetDateTime::now_utc(),
        })
        .and_then(|ctx| execute(&ctx, &cli.command, &mut out))
        .and_then(|exit| out.flush().map(|()| exit));
    match outcome {
        Ok(exit) => exit.into(),
        Err(error) => {
            // What was written before the failure comes first, then the error.
            let _ = out.flush();
            if !matches!(error, CliError::Closed) {
                output::error(&error, cli.verbose);
            }
            error.exit().into()
        }
    }
}

/// Runs one command.
fn execute(ctx: &Context, command: &Command, out: &mut Output) -> Result<Exit, CliError> {
    match command {
        Command::Run => return commands::run::run(ctx, out),
        Command::Status => commands::status::run(ctx, out)?,
        Command::Inventory(args) => commands::inventory::run(ctx, args, out)?,
        Command::Watch(args) => commands::watch::run(ctx, args, out)?,
        Command::Sessions(args) => commands::sessions::run(ctx, args, out)?,
        Command::Events(args) => commands::events::run(ctx, args, out)?,
        Command::Report(args) => commands::report::run(ctx, args, out)?,
        Command::Mark(args) => commands::mark::run(ctx, args, out)?,
        Command::Doctor => commands::doctor::run(ctx, out)?,
        Command::Export(args) => commands::export::run(ctx, args, out)?,
        Command::Sync(args) => commands::sync::run(ctx, args, out)?,
        Command::Service(args) => commands::service::run(ctx, args, out)?,
        Command::Config(args) => commands::config::run(ctx, args, out)?,
    }
    Ok(Exit::Success)
}
