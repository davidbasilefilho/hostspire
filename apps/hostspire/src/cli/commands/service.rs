//! `hostspire service install|uninstall|start|stop|restart|status`.
//!
//! Only these commands, and `hostspire setup`, register, remove or control the service: nothing
//! else installs or deletes.

use serde_json::json;

use crate::cli::args::{ServiceArgs, ServiceCommand};
use crate::cli::commands::status::{registration_word, run_word, service_hint, service_json};
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::output::{Cell, Output};
use crate::config::UpdateMode;
use crate::service::{self, InstallOptions, InstallOutcome};

/// What happened to a registration or a copy, in a word.
pub(super) fn outcome_word(outcome: InstallOutcome) -> &'static str {
    match outcome {
        InstallOutcome::Created => "created",
        InstallOutcome::Updated => "updated",
        InstallOutcome::Unchanged => "unchanged",
    }
}

/// Asks whether to remove the service, where a question may be asked and `--yes` did not say so.
/// A script, a pipe and `--json` are never asked, so that what succeeded before still does.
fn confirm_uninstall(ctx: &Context, yes: bool) -> Result<(), CliError> {
    if yes {
        return Ok(());
    }
    let Some(mut prompter) = ctx.prompter() else {
        return Ok(());
    };
    let confirmed = prompter.confirm(
        "Stop the service and remove its registration?",
        "Recording stops until you install it again. Your data stays where it is.",
        false,
    )?;
    if confirmed {
        Ok(())
    } else {
        Err(CliError::Cancelled)
    }
}

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Cancelled`] when the person answers no to the confirmation of `uninstall`,
/// [`CliError::Service`] when the system refuses or the daemon next to this command is missing,
/// [`CliError::Config`] when the configuration cannot be used, and the errors of writing the result.
pub fn run(ctx: &Context, args: &ServiceArgs, out: &mut Output) -> Result<(), CliError> {
    let mut page = out.page();
    let mut notes = Vec::new();
    let (command, data) = match &args.command {
        ServiceCommand::Install(install) => {
            let config = ctx.config()?;
            ctx.interaction
                .working("Registering the service and starting it...");
            let done = service::install(
                &ctx.paths,
                &config,
                InstallOptions {
                    auto_update: install.auto_update,
                },
            )?;
            let automatic = install.auto_update || config.updates == UpdateMode::Auto;
            page.fields(&[
                ("Registration", Cell::plain(outcome_word(done.registration))),
                (
                    "Service copy of hostspired",
                    Cell::plain(outcome_word(done.executable)),
                ),
                (
                    "Service",
                    Cell::plain(if done.started {
                        "started now"
                    } else {
                        "already running"
                    }),
                ),
                (
                    "Automatic updates",
                    Cell::plain(if automatic { "on" } else { "off" }),
                ),
            ]);
            notes.push(
                "The service starts at every login. `hostspire status` shows what it does."
                    .to_owned(),
            );
            if done.configuration_written {
                notes.push(
                    "The configuration file was rewritten to turn automatic updates on; its comments are now the documentation of every key."
                        .to_owned(),
                );
            }
            (
                "service install",
                json!({
                    "registration": outcome_word(done.registration),
                    "executable": outcome_word(done.executable),
                    "started": done.started,
                    "configuration_written": done.configuration_written,
                    "automatic_updates": automatic,
                }),
            )
        }
        ServiceCommand::Uninstall(uninstall) => {
            confirm_uninstall(ctx, uninstall.yes)?;
            ctx.interaction
                .working("Stopping the service and removing its registration...");
            service::uninstall(&ctx.paths)?;
            page.text("The service is stopped and unregistered. Your data stays where it is.");
            notes.push(
                "`hostspire setup` or `hostspire service install` registers it again; the data folder is yours to delete."
                    .to_owned(),
            );
            ("service uninstall", json!({ "uninstalled": true }))
        }
        ServiceCommand::Start => {
            service::start(&ctx.paths)?;
            page.text("The service is started.");
            ("service start", json!({ "started": true }))
        }
        ServiceCommand::Stop => {
            service::stop(&ctx.paths)?;
            page.text("The service is stopped and stays stopped until `hostspire service start`.");
            ("service stop", json!({ "stopped": true }))
        }
        ServiceCommand::Restart => {
            service::restart(&ctx.paths)?;
            page.text("The service is restarted.");
            ("service restart", json!({ "restarted": true }))
        }
        ServiceCommand::Status => {
            let status = service::status(&ctx.paths)?;
            page.fields(&[
                (
                    "Registration",
                    Cell::plain(registration_word(&status.registration)),
                ),
                ("State", Cell::plain(run_word(status.run))),
            ]);
            notes.extend(service_hint(&status, &ctx.paths));
            ("service status", service_json(&status))
        }
    };
    out.result(command, ctx.now, &data, &page, &notes)
}
