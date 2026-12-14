//! `hostspire setup`: the first step after the installation, in a few questions.
//!
//! It asks, in this order, when to record, whether new versions install themselves, whether the
//! machines share their data through a private Git repository, and only then what of that data may
//! leave. It ends with a summary and one confirmation, and only then changes anything: it makes or
//! prepares the repository, writes the configuration and installs or removes the service, with the
//! functions that `sync setup`, `service install` and `service uninstall` use. Cancelled before the confirmation it changes
//! nothing.
//!
//! Every answer also has a flag and `--yes` takes the rest, so the same setup runs without a
//! person. Without a terminal, or with `--json`, nothing is asked.

mod plan;

use serde_json::json;

use self::plan::{Given, Plan, Present, Record, Sharing, decide};
use crate::cli::args::{RecordChoice, SetupWizardArgs};
use crate::cli::ask::Prompter;
use crate::cli::commands::service::outcome_word;
use crate::cli::commands::sync::{connect, make_repository};
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::output::{self, Cell, Output};
use crate::config::{Config, UpdateMode};
use crate::paths::replace_private;
use crate::service::{self, InstallOptions, Installed};
use crate::sync::Setup;

/// What the flags already answered.
fn answered_by_flags(args: &SetupWizardArgs) -> Given {
    let flag = |on: bool, off: bool| match (on, off) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    };
    let sharing = match (&args.remote, &args.create, args.no_sync) {
        (Some(address), _, _) => Some(Sharing::Address(address.clone())),
        (_, Some(name), _) => Some(Sharing::Create(name.clone())),
        (_, _, true) => Some(Sharing::Off),
        _ => None,
    };
    Given {
        record: args.record.map(|choice| match choice {
            RecordChoice::Always => Record::Always,
            RecordChoice::OnRequest => Record::OnRequest,
        }),
        auto_update: flag(args.auto_update, args.no_auto_update),
        sharing,
        programs: flag(args.share_programs, args.no_share_programs),
        projects: flag(args.share_projects, args.no_share_projects),
        yes: args.yes,
    }
}

/// What is set now: the configuration and whether the service is registered.
fn present_settings(ctx: &Context, config: &Config) -> Present {
    Present {
        registered: service::is_registered(&ctx.paths),
        set_up: ctx.paths.setup_marker().is_file(),
        auto_update: config.updates == UpdateMode::Auto,
        remote_set: !config.sync.remote.is_empty(),
        programs: config.sync.include_processes,
        projects: config.sync.include_projects,
    }
}

/// What the person sees before the confirmation, on standard error.
fn show_summary(plan: &Plan, present: &Present) {
    output::note("");
    output::note("Setup will do this:");
    for line in plan.summary(present) {
        output::note(&format!("  - {line}"));
    }
    output::note("");
}

/// Asks the one confirmation, where a person can answer it.
fn confirm(
    prompter: Option<Box<dyn Prompter>>,
    plan: &Plan,
    present: &Present,
) -> Result<(), CliError> {
    let Some(mut prompter) = prompter else {
        return Ok(());
    };
    show_summary(plan, present);
    let confirmed = prompter.confirm(
        "Make these changes?",
        "Nothing has been changed yet. Answer no to leave everything as it is.",
        true,
    )?;
    if confirmed {
        Ok(())
    } else {
        Err(CliError::Cancelled)
    }
}

/// What the repository step found: how it is shared and what happened to the repository.
struct Shared {
    /// What goes into the configuration as the address, empty for none.
    remote: String,
    /// The word for the result.
    how: &'static str,
    /// What preparing the repository did, when it was prepared.
    prepared: Option<Setup>,
}

/// Makes or prepares the repository, which is the step that can fail on the network and so comes
/// before anything is written.
fn share(ctx: &Context, plan: &Plan, config: &Config) -> Result<Shared, CliError> {
    match &plan.sharing {
        Sharing::Off => Ok(Shared {
            remote: String::new(),
            how: "off",
            prepared: None,
        }),
        Sharing::Keep => Ok(Shared {
            remote: config.sync.remote.clone(),
            how: "kept",
            prepared: None,
        }),
        Sharing::Address(address) => Ok(Shared {
            remote: address.clone(),
            how: "address",
            prepared: Some(connect(ctx, address)?),
        }),
        Sharing::Create(name) => {
            let address = make_repository(ctx, name)?;
            match connect(ctx, &address) {
                Ok(prepared) => Ok(Shared {
                    remote: address,
                    how: "created",
                    prepared: Some(prepared),
                }),
                Err(error) => {
                    output::note(&format!(
                        "The private repository {address} was created. Finish with `hostspire setup --remote {address}`."
                    ));
                    Err(error)
                }
            }
        }
    }
}

/// The configuration after the answers: what was asked changes, and the rest stays.
fn changed(config: &Config, plan: &Plan, remote: String) -> Config {
    let mut config = config.clone();
    config.updates = match (plan.auto_update, config.updates) {
        (true, _) => UpdateMode::Auto,
        // Not automatic, but not turned off by this either: `off` stays `off`.
        (false, UpdateMode::Auto) => UpdateMode::Notify,
        (false, other) => other,
    };
    config.sync.remote = remote;
    config.sync.include_processes = plan.programs;
    config.sync.include_projects = plan.projects;
    config
}

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Usage`] when an answer is missing where nothing may be asked,
/// [`CliError::Cancelled`] when the person cancels or declines the confirmation,
/// [`CliError::Config`] when the configuration cannot be used or written,
/// [`CliError::Sync`] when the repository cannot be made or reached, and [`CliError::Service`]
/// when the service cannot be installed.
pub fn run(ctx: &Context, args: &SetupWizardArgs, out: &mut Output) -> Result<(), CliError> {
    // Before anything is asked or made: a configuration that cannot be used ends the setup.
    let config = ctx.config()?;
    let present = present_settings(ctx, &config);
    let answers = answered_by_flags(args);
    let plan = decide(&answers, &present, ctx.prompter())?;
    if !answers.yes {
        confirm(ctx.prompter(), &plan, &present)?;
    }

    let shared = share(ctx, &plan, &config)?;
    let updated = changed(&config, &plan, shared.remote.clone());
    if let Err(error) = ctx.save_config(&updated) {
        if shared.how == "created" {
            output::note(
                "The private repository was made; `hostspire setup --remote` with its address finishes the setup.",
            );
        }
        return Err(error);
    }
    let installed: Option<Installed> = match plan.record {
        Record::Always => {
            ctx.interaction
                .working("Registering the service and starting it...");
            match service::install(&ctx.paths, &updated, InstallOptions { auto_update: false }) {
                Ok(done) => Some(done),
                Err(error) => {
                    output::note(
                        "The configuration was saved. `hostspire service install` finishes the setup.",
                    );
                    return Err(error.into());
                }
            }
        }
        Record::OnRequest => {
            // A service that stayed would go on recording what the person just said not to.
            if present.registered {
                ctx.interaction
                    .working("Stopping the service and removing it...");
                if let Err(error) = service::uninstall(&ctx.paths) {
                    output::note(
                        "The configuration was saved, and the service may still run with the settings it started with. `hostspire service uninstall` finishes the setup.",
                    );
                    return Err(error.into());
                }
            }
            None
        }
    };

    replace_private(&ctx.paths.setup_marker(), b"").map_err(|source| CliError::Io {
        action: "everything was set up, but not remembered, so the next setup offers the defaults; check that the data folder is writable",
        source,
    })?;

    let mut page = out.page();
    page.text("Setup is done.");
    page.fields(&[
        (
            "Recording",
            Cell::plain(if installed.is_some() {
                "always, from every login"
            } else {
                "only when asked, with `hostspire run`"
            }),
        ),
        (
            "Automatic updates",
            Cell::plain(if plan.auto_update { "on" } else { "off" }),
        ),
        (
            "Sharing",
            Cell::plain(match shared.how {
                "off" => "off",
                "kept" => "through the repository that was set",
                "created" => "through a new private repository",
                _ => "through the repository you named",
            }),
        ),
    ]);
    if let Some(done) = &installed {
        page.text(&format!(
            "The service is {}.",
            if done.started {
                "started now"
            } else {
                "running"
            }
        ));
    }
    let mut notes = vec![
        "`hostspire doctor` lists which sources this machine offers, and `hostspire status` shows what is recorded."
            .to_owned(),
    ];
    if installed.is_none() {
        notes.push("`hostspire run` records in a terminal until you press Ctrl+C.".to_owned());
    }
    if matches!(shared.prepared, Some(Setup::Existing)) {
        notes.push(
            "The repository already holds hostspire data; nothing was written to it.".to_owned(),
        );
    }
    let recording = match plan.record {
        Record::Always => "always",
        Record::OnRequest => "on-request",
    };
    let service = installed.map(|done| {
        json!({
            "registration": outcome_word(done.registration),
            "executable": outcome_word(done.executable),
            "started": done.started,
        })
    });
    let data = json!({
        "recording": recording,
        "service": service,
        "automatic_updates": plan.auto_update,
        "sharing": shared.how,
        "include_processes": plan.programs,
        "include_projects": plan.projects,
        "configuration_written": true,
    });
    out.result("setup", ctx.now, &data, &page, &notes)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use time::OffsetDateTime;

    use super::*;
    use crate::cli::args::ColorChoice;
    use crate::cli::ask::{Asked, Check, Interaction};
    use crate::paths::Paths;

    /// A person who gives the same answer to the confirmation.
    struct Answers(Result<bool, ()>);

    impl Prompter for Answers {
        fn confirm(&mut self, _: &str, _: &str, _: bool) -> Result<bool, Asked> {
            self.0.map_err(|()| Asked::Cancelled)
        }

        fn select(&mut self, _: &str, _: &str, _: &[String], at: usize) -> Result<usize, Asked> {
            Ok(at)
        }

        fn text(&mut self, _: &str, _: &str, _: Check) -> Result<String, Asked> {
            Ok(String::new())
        }
    }

    // Mistake caught: a configuration that the person wrote by hand before the first setup taken for an
    // earlier setup that chose to record only on request, so that Enter leaves the service out.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_configuration_written_by_hand_is_not_an_earlier_setup() {
        let root = tempfile::tempdir().expect("a temporary folder");
        let ctx = Context {
            paths: Paths::under(root.path()),
            now: OffsetDateTime::UNIX_EPOCH,
            interaction: Interaction::detect(true, ColorChoice::Never, true),
        };
        ctx.paths.create_private_folders().expect("the folders");
        fs::write(ctx.paths.config_file(), "updates = \"auto\"\n").expect("written");
        let config = ctx.config().expect("a configuration");

        let present = present_settings(&ctx, &config);

        assert!(!present.set_up);
        let yes = Given {
            yes: true,
            ..Given::default()
        };
        let plan = decide(&yes, &present, None).expect("a plan");
        assert_eq!(plan.record, Record::Always);
        assert!(plan.auto_update, "what the file says is kept");
    }

    // Mistake caught: a person who answers no, or cancels the last question, getting the changes
    // anyway, the removal of the service among them.
    #[test]
    fn the_changes_are_made_only_after_a_yes() {
        let plan = Plan {
            record: Record::OnRequest,
            auto_update: false,
            sharing: Sharing::Off,
            programs: false,
            projects: false,
        };
        let present = Present {
            registered: true,
            set_up: true,
            auto_update: false,
            remote_set: false,
            programs: false,
            projects: false,
        };
        let answer = |answer| confirm(Some(Box::new(Answers(answer))), &plan, &present);

        assert!(answer(Ok(true)).is_ok());
        assert!(matches!(answer(Ok(false)), Err(CliError::Cancelled)));
        assert!(matches!(answer(Err(())), Err(CliError::Cancelled)));
    }
}
