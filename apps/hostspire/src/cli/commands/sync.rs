//! `hostspire sync setup|preview|now|status|machines|pull`.
//!
//! Nothing here sends anything unless the command says so: `preview` and `status` never touch the
//! network and change nothing, `machines`, `pull`, `setup` and `now` talk to the repository because
//! that is what they are for, and only `setup --create` (or `hostspire setup`) makes a repository,
//! always a private one.
//! The address of the repository is never printed, because an address can hold a credential.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::cli::args::{PreviewArgs, PullArgs, SetupArgs, SyncArgs, SyncCommand};
use crate::cli::context::{Context, Heartbeat};
use crate::cli::error::CliError;
use crate::cli::history::NOTHING_RECORDED;
use crate::cli::output::format;
use crate::cli::output::{self, Cell, Column, Output, Table, Tone};
use crate::cli::pick::{self, Repository};
use crate::config::Config;
use crate::daemon::StoreSource;
use crate::model::Uuid;
use crate::paths::Paths;
use crate::store::ExportOptions;
use crate::sync::preview as preview_files;
use crate::sync::{
    self, Cancel, Config as SyncConfig, Identity, Outcome, Selection, Setup, SyncError,
    Synchroniser, create_private_repository,
};

/// The most publications in one run, as in the service: each publishes a limited amount, so this
/// bounds a catch-up after a long time offline, and running the command again goes on.
const MOST_ROUNDS: usize = 64;

/// What the next step is when nothing is set up.
const NOT_SET_UP: &str = "run `hostspire setup` to be asked, or `hostspire sync setup <address>` with the address of an empty private repository, or `hostspire sync setup --create <name>` to make one with the GitHub CLI";

/// The synchroniser of the configured repository.
fn synchroniser(paths: &Paths, config: &Config) -> Result<Synchroniser, CliError> {
    if config.sync.remote.is_empty() {
        return Err(CliError::missing(
            "synchronisation is not set up",
            NOT_SET_UP,
        ));
    }
    Ok(Synchroniser::open(SyncConfig::new(
        paths.sync_dir(),
        &config.sync.remote,
    ))?)
}

/// What leaves this machine, as the configuration says.
fn options(config: &Config) -> ExportOptions {
    ExportOptions {
        include_processes: config.sync.include_processes,
        include_projects: config.sync.include_projects,
    }
}

/// Ids for a line.
fn listed(ids: &[Uuid]) -> String {
    if ids.is_empty() {
        "none".to_owned()
    } else {
        ids.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Missing`] when synchronisation is not set up or has nothing to publish yet,
/// [`CliError::Sync`] when the repository cannot be used or reached, [`CliError::Usage`] for an
/// address or a machine that cannot be used, and the errors of reading the history.
pub fn run(ctx: &Context, args: &SyncArgs, out: &mut Output) -> Result<(), CliError> {
    match &args.command {
        SyncCommand::Setup(setup) => run_setup(ctx, setup, out),
        SyncCommand::Preview(preview) => run_preview(ctx, preview, out),
        SyncCommand::Now => run_now(ctx, out),
        SyncCommand::Status => run_status(ctx, out),
        SyncCommand::Machines => run_machines(ctx, out),
        SyncCommand::Pull(pull) => run_pull(ctx, pull, out),
    }
}

/// Makes the private repository that `name` says with the GitHub CLI, and gives its address.
pub(super) fn make_repository(ctx: &Context, name: &str) -> Result<String, CliError> {
    ctx.interaction
        .working("Making the private repository with the GitHub CLI...");
    Ok(create_private_repository(
        Path::new("gh"),
        name,
        &Cancel::new(),
    )?)
}

/// Prepares the repository at `address`: it gets the hostspire marker when it is empty.
pub(super) fn connect(ctx: &Context, address: &str) -> Result<Setup, CliError> {
    ctx.interaction
        .working("Preparing the repository, which needs the network...");
    Ok(Synchroniser::open(SyncConfig::new(ctx.paths.sync_dir(), address))?.setup(ctx.now)?)
}

/// Prepares the repository and remembers its address, after it was named or made.
fn finish_setup(ctx: &Context, mut config: Config, address: &str) -> Result<Setup, CliError> {
    let done = connect(ctx, address)?;
    config.sync.remote = address.to_owned();
    ctx.save_config(&config)?;
    Ok(done)
}

fn run_setup(ctx: &Context, args: &SetupArgs, out: &mut Output) -> Result<(), CliError> {
    // Before anything is made: a configuration that cannot be saved must not cost a repository.
    let config = ctx.config()?;
    let wanted = match (&args.remote, &args.create) {
        (Some(address), None) => Repository::Address(address.clone()),
        (None, Some(name)) => Repository::Create(name.clone()),
        _ => match ctx.prompter() {
            Some(mut prompter) => pick::repository(prompter.as_mut())?,
            None => {
                return Err(CliError::usage(
                    "no repository was named",
                    "give the address of an empty private repository, or `--create NAME` to make one",
                ));
            }
        },
    };
    let (address, made) = match wanted {
        Repository::Address(address) => (address, false),
        Repository::Create(name) => (make_repository(ctx, &name)?, true),
    };
    let done = finish_setup(ctx, config, &address);
    if made && done.is_err() {
        output::note(&format!(
            "The private repository {address} was created. Finish with `hostspire sync setup {address}`."
        ));
    }
    let done = done?;
    let repository = match done {
        Setup::Created => "created",
        Setup::Existing => "existing",
    };
    let mut page = out.page();
    page.text("Synchronisation is set up.");
    page.text(match done {
        Setup::Created => "The repository was empty and now holds the hostspire marker.",
        Setup::Existing => {
            "The repository already holds hostspire data; nothing was written to it."
        }
    });
    if made {
        page.text(&format!("Made the private repository {address}."));
    }
    let notes = vec![
        "The address is saved in the configuration file, whose comments are now the documentation of every key."
            .to_owned(),
        "Restart the service so that it publishes: `hostspire service restart`. `hostspire sync preview` shows what it will publish."
            .to_owned(),
    ];
    let data = json!({
        "repository": repository,
        "made_with_gh": made,
        "address": made.then_some(address),
        "remote_saved": true,
    });
    out.result("sync setup", ctx.now, &data, &page, &notes)
}

/// Whether the configuration file was written after the instance of the service that runs started,
/// which is when it read the file and said who it is in a file of its own.
fn changed_since_the_start(paths: &Paths) -> bool {
    let written = |file: &Path| fs::metadata(file).and_then(|file| file.modified()).ok();
    match (
        written(paths.config_file()),
        written(&paths.instance_file()),
    ) {
        (Some(configuration), Some(start)) => configuration > start,
        _ => false,
    }
}

fn run_preview(ctx: &Context, args: &PreviewArgs, out: &mut Output) -> Result<(), CliError> {
    let config = ctx.config()?;
    let known = Identity::peek(ctx.paths.data_dir());
    let id = known.unwrap_or_else(Uuid::nil);
    let mut notes = Vec::new();
    if known.is_none() {
        notes.push(
            "This machine has no id yet: the service issues it at its first synchronisation, so the files below carry an all-zero id."
                .to_owned(),
        );
    }
    if config.sync.remote.is_empty() {
        notes.push(format!("Nothing is published yet: {NOT_SET_UP}."));
    }
    // Opened for reading, so that the service can go on writing and nothing here changes.
    let files = match ctx.read_store()? {
        Some(store) => {
            if Heartbeat::read(&store)?.alive(ctx.now) && changed_since_the_start(&ctx.paths) {
                notes.push(
                    "The configuration changed after the service started, and the service still publishes with the settings it started with. These files follow the new ones: run `hostspire service restart` to use them."
                        .to_owned(),
                );
            }
            let name = sync::display_name(&config.sync.machine_name, id);
            let mut source = StoreSource::new(store, name, options(&config));
            preview_files(&mut source, id, ctx.now)?
        }
        None => {
            notes.push(NOTHING_RECORDED.to_owned());
            Vec::new()
        }
    };

    let mut page = out.page();
    if files.is_empty() {
        page.text("Nothing waits to be published.");
    } else if args.list {
        let mut table = Table::new(vec![Column::left("File").flexible(), Column::right("Size")]);
        for (path, bytes) in &files {
            table.push(vec![
                Cell::plain(path),
                Cell::plain(format::bytes(bytes.len() as f64)),
            ]);
        }
        page.table(&table);
    } else {
        for (path, bytes) in &files {
            page.blank();
            page.text(&format!("File {path} ({} bytes):", bytes.len()));
            for line in String::from_utf8_lossy(bytes).lines() {
                page.text(line);
            }
        }
    }
    let entries: Vec<Value> = files
        .iter()
        .map(|(path, bytes)| {
            if args.list {
                json!({ "path": path, "bytes": bytes.len() })
            } else {
                json!({
                    "path": path,
                    "bytes": bytes.len(),
                    "content": String::from_utf8_lossy(bytes),
                })
            }
        })
        .collect();
    let data = json!({
        "machine": id,
        "machine_id_issued": known.is_some(),
        "remote_configured": !config.sync.remote.is_empty(),
        "files": entries,
    });
    out.result("sync preview", ctx.now, &data, &page, &notes)
}

fn run_now(ctx: &Context, out: &mut Output) -> Result<(), CliError> {
    let config = ctx.config()?;
    let synchroniser = synchroniser(&ctx.paths, &config)?;
    let stored = match ctx.read_store()? {
        Some(store) => store.latest_inventory()?,
        None => None,
    };
    let Some((_, inventory)) = stored else {
        return Err(CliError::missing(
            "this machine has not been inventoried yet, so it has no identity to publish under",
            "start the service with `hostspire service start`, or record in this terminal with `hostspire run`, and try again",
        ));
    };
    let identity = Identity::resolve(ctx.paths.data_dir(), &sync::fingerprint(&inventory))?;
    let name = sync::display_name(&config.sync.machine_name, identity.machine);
    let mut source = StoreSource::new(ctx.write_store()?, name, options(&config));
    ctx.interaction
        .working("Publishing to the repository, which needs the network...");

    let (mut files, mut remaining) = (0, 0);
    for _ in 0..MOST_ROUNDS {
        match synchroniser.publish(identity.machine, &mut source, OffsetDateTime::now_utc())? {
            Outcome::Synchronised {
                files: added,
                remaining: left,
            } => {
                files += added;
                remaining = left;
                if left == 0 {
                    break;
                }
            }
            Outcome::Offline => return Err(CliError::Sync(SyncError::Offline)),
        }
    }

    let mut page = out.page();
    page.text(&if files == 0 {
        "Everything was already published.".to_owned()
    } else {
        format!("Published {files} files.")
    });
    let mut notes = Vec::new();
    if remaining > 0 {
        notes.push(format!(
            "{remaining} closed hours still wait: run `hostspire sync now` again."
        ));
    }
    if identity.reissued {
        notes.push(
            "The hardware changed since this machine got its id, so it now has a new one and publishes under it."
                .to_owned(),
        );
    }
    let data = json!({
        "files": files,
        "remaining_hours": remaining,
        "machine": identity.machine,
        "id_reissued": identity.reissued,
    });
    out.result("sync now", ctx.now, &data, &page, &notes)
}

fn run_status(ctx: &Context, out: &mut Output) -> Result<(), CliError> {
    let clock = out.clock();
    let config = ctx.config()?;
    let configured = !config.sync.remote.is_empty();
    let id = Identity::peek(ctx.paths.data_dir());
    let job = match ctx.read_store()? {
        Some(store) => store.jobs()?.into_iter().find(|job| job.name == sync::JOB),
        None => None,
    };
    let name = id.map(|id| sync::display_name(&config.sync.machine_name, id));

    let mut page = out.page();
    page.fields(&[
        (
            "Repository",
            if configured {
                Cell::plain("set")
            } else {
                Cell::tone("not set up", Tone::Quiet)
            },
        ),
        (
            "Machine id",
            id.map_or_else(
                || Cell::tone("not issued yet", Tone::Quiet),
                |id| Cell::plain(id.to_string()),
            ),
        ),
        (
            "Machine name",
            name.as_ref()
                .map_or_else(|| Cell::tone("unknown", Tone::Quiet), Cell::plain),
        ),
        (
            "Every",
            Cell::plain(format!("{} minutes", config.sync.interval_minutes)),
        ),
        (
            "Last published",
            job.as_ref().and_then(|job| job.last_success).map_or_else(
                || Cell::tone("never", Tone::Quiet),
                |at| Cell::plain(clock.minutes(at)),
            ),
        ),
        (
            "Last error",
            job.as_ref()
                .and_then(|job| job.last_error.as_deref())
                .map_or_else(|| Cell::plain("none"), |error| Cell::tone(error, Tone::Bad)),
        ),
    ]);
    let mut notes = Vec::new();
    if !configured {
        notes.push(format!("Synchronisation is off: {NOT_SET_UP}."));
    } else if job.is_none() {
        notes.push(
            "The service has not synchronised yet. `hostspire sync preview --list` shows what it will publish, and `hostspire sync now` publishes it now."
                .to_owned(),
        );
    }
    let data = json!({
        "configured": configured,
        "interval_minutes": config.sync.interval_minutes,
        "machine": id,
        "machine_name": name,
        "include_processes": config.sync.include_processes,
        "include_projects": config.sync.include_projects,
        "job": serde_json::to_value(&job)?,
    });
    out.result("sync status", ctx.now, &data, &page, &notes)
}

fn run_machines(ctx: &Context, out: &mut Output) -> Result<(), CliError> {
    let config = ctx.config()?;
    ctx.interaction
        .working("Reading the machines of the repository...");
    let machines = synchroniser(&ctx.paths, &config)?.machines()?;
    let own = Identity::peek(ctx.paths.data_dir());
    let mut page = out.page();
    if machines.is_empty() {
        page.text("The repository has no machine yet.");
    } else {
        let mut table = Table::new(vec![
            Column::left("Machine id"),
            Column::left("Name").flexible(),
            Column::left("Pulled"),
            Column::left("Note"),
        ]);
        for info in &machines {
            table.push(vec![
                Cell::plain(info.id.to_string()),
                info.name
                    .as_ref()
                    .map_or_else(|| Cell::tone("unknown", Tone::Quiet), Cell::plain),
                Cell::plain(if info.pulled { "yes" } else { "no" }),
                Cell::plain(if own == Some(info.id) {
                    "this machine"
                } else {
                    ""
                }),
            ]);
        }
        page.table(&table);
    }
    let notes = vec![
        "`hostspire sync pull <machine>` fetches the files of a machine, and `hostspire sessions --machine <id>` reads them."
            .to_owned(),
    ];
    let data = json!({
        "machines": machines
            .iter()
            .map(|info| json!({
                "id": info.id,
                "name": info.name,
                "pulled": info.pulled,
                "this_machine": own == Some(info.id),
            }))
            .collect::<Vec<_>>(),
    });
    out.result("sync machines", ctx.now, &data, &page, &notes)
}

/// A pull that names no machine where nothing may be asked.
fn no_machine_named() -> CliError {
    CliError::usage(
        "no machine was named",
        "give a machine id or name, or `--all`",
    )
}

fn run_pull(ctx: &Context, args: &PullArgs, out: &mut Output) -> Result<(), CliError> {
    // Before the repository is opened, so that a script learns at once what it left out.
    if args.machine.is_none() && !args.all && !ctx.interaction.can_ask() {
        return Err(no_machine_named());
    }
    let config = ctx.config()?;
    let synchroniser = synchroniser(&ctx.paths, &config)?;
    let selection = match (&args.machine, args.all) {
        (_, true) => {
            Selection::AllBut(Identity::peek(ctx.paths.data_dir()).unwrap_or_else(Uuid::nil))
        }
        (Some(wanted), false) => {
            let id = match Uuid::parse_str(wanted.trim()) {
                Ok(id) => id,
                Err(_) => {
                    let named: Vec<Uuid> = synchroniser
                        .machines()?
                        .into_iter()
                        .filter(|info| {
                            info.name
                                .as_deref()
                                .is_some_and(|name| name.eq_ignore_ascii_case(wanted.trim()))
                        })
                        .map(|info| info.id)
                        .collect();
                    match named.as_slice() {
                        [one] => *one,
                        [] => {
                            return Err(CliError::missing(
                                format!("no machine called `{wanted}` is in the repository"),
                                "`hostspire sync machines` lists them",
                            ));
                        }
                        _ => {
                            return Err(CliError::usage(
                                format!("`{wanted}` names several machines"),
                                "use the id that `hostspire sync machines` lists",
                            ));
                        }
                    }
                }
            };
            Selection::Machines(vec![id])
        }
        (None, false) => {
            let Some(mut prompter) = ctx.prompter() else {
                return Err(no_machine_named());
            };
            let id = pick::machine_of(ctx, &synchroniser, prompter.as_mut())?;
            Selection::Machines(vec![id])
        }
    };
    ctx.interaction
        .working("Fetching the files of the machines, which needs the network...");
    let pulled = synchroniser.pull(&selection)?;

    let mut page = out.page();
    page.fields(&[
        ("Fetched", Cell::plain(listed(&pulled.fetched))),
        (
            "Not fetched",
            Cell::tone(
                listed(&pulled.failed),
                if pulled.failed.is_empty() {
                    Tone::Quiet
                } else {
                    Tone::Bad
                },
            ),
        ),
        (
            "Not in the repository",
            Cell::tone(
                listed(&pulled.missing),
                if pulled.missing.is_empty() {
                    Tone::Quiet
                } else {
                    Tone::Bad
                },
            ),
        ),
    ]);
    let data = json!({
        "fetched": pulled.fetched,
        "failed": pulled.failed,
        "missing": pulled.missing,
    });
    out.result("sync pull", ctx.now, &data, &page, &[])?;
    if pulled.failed.is_empty() && pulled.missing.is_empty() {
        Ok(())
    } else {
        Err(CliError::missing(
            "some machines could not be fetched",
            "`hostspire sync machines` lists the machines of the repository; run the pull again for the ones that failed",
        ))
    }
}
