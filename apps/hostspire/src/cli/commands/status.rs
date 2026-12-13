//! `hostspire status`: whether the service runs, what each of its jobs does, and what to do next.
//!
//! The answer comes from three places that can each be missing: the service manager of the
//! system, the database that the service writes, and the configuration file. A missing or broken
//! one is reported with the next step, and the others are still shown.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::cli::context::{Context, Heartbeat};
use crate::cli::error::CliError;
use crate::cli::history::NOTHING_RECORDED;
use crate::cli::output::format::{self, name_of};
use crate::cli::output::{Cell, Column, Output, Table, Tone};
use crate::daemon;
use crate::paths::Paths;
use crate::service::{self, Registration, RunState, ServiceStatus};
use crate::store::Lifecycle;

/// The registration in words.
pub fn registration_word(registration: &Registration) -> &'static str {
    match registration {
        Registration::NotInstalled => "not installed",
        Registration::Current => "installed, up to date",
        Registration::Stale { .. } => "installed, out of date",
    }
}

/// The run state in words.
pub fn run_word(run: RunState) -> &'static str {
    match run {
        RunState::Running => "running",
        RunState::Stopped => "stopped",
        RunState::Failed => "stopped after a failure",
    }
}

/// The registration and the run state of the service as JSON.
pub fn service_json(status: &ServiceStatus) -> Value {
    let registration = match status.registration {
        Registration::NotInstalled => "not_installed",
        Registration::Current => "current",
        Registration::Stale { .. } => "stale",
    };
    let run = match status.run {
        RunState::Running => "running",
        RunState::Stopped => "stopped",
        RunState::Failed => "failed",
    };
    json!({
        "registration": registration,
        "run": run,
        "program_exists": status.program_exists,
    })
}

/// What to do about the state of the service, if anything.
pub fn service_hint(status: &ServiceStatus, paths: &Paths) -> Option<String> {
    match (&status.registration, status.run) {
        (Registration::NotInstalled, _) => Some(
            "The service is not installed. Run `hostspire service install` to record in the background at every login."
                .to_owned(),
        ),
        (Registration::Stale { .. }, _) => Some(
            "The service registration is out of date. Run `hostspire service install` to repair it."
                .to_owned(),
        ),
        _ if !status.program_exists => Some(
            "The program the service runs is missing. Run `hostspire service install` to put it back."
                .to_owned(),
        ),
        (_, RunState::Failed) => Some(format!(
            "The service stopped after a failure. Its log files are in {}; run `hostspire service restart` once the cause is fixed.",
            paths.log_dir().display()
        )),
        (_, RunState::Stopped) => Some(
            "The service is installed but not running. Run `hostspire service start`.".to_owned(),
        ),
        (_, RunState::Running) => None,
    }
}

/// What the database says about itself.
struct Database {
    bytes: u64,
    schema: u32,
}

/// The size of the database with the changes that SQLite keeps beside it until it folds them in.
fn size_on_disk(database: &Path) -> u64 {
    let mut beside = database.as_os_str().to_owned();
    beside.push("-wal");
    [database, Path::new(&beside)]
        .iter()
        .filter_map(|path| fs::metadata(path).ok())
        .map(|metadata| metadata.len())
        .sum()
}

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Store`] when the database exists and cannot be read, and [`CliError::Config`] when
/// the configuration is invalid, after everything that could be found has been shown.
pub fn run(ctx: &Context, out: &mut Output) -> Result<(), CliError> {
    let clock = out.clock();
    let manager = service::status(&ctx.paths);
    let config = ctx.config();
    let store = ctx.read_store()?;
    let (heartbeat, jobs, database) = match &store {
        Some(store) => (
            Heartbeat::read(store)?,
            store.jobs()?,
            Some(Database {
                bytes: size_on_disk(&ctx.paths.database()),
                schema: store.schema_version()?,
            }),
        ),
        None => (
            Heartbeat {
                state: None,
                at: None,
            },
            Vec::new(),
            None,
        ),
    };
    let alive = heartbeat.alive(ctx.now);
    let age = heartbeat.age(ctx.now);
    let available = daemon::update::available(&ctx.paths);
    let mut notes = Vec::new();
    if let Some(reason) = daemon::update::attention(&ctx.paths) {
        notes.push(format!(
            "The service does not follow the installed command: {reason}"
        ));
    }

    let daemon_cell = if alive {
        let state = heartbeat
            .state
            .map_or(Lifecycle::Running, |(state, _)| state);
        let word = format!(
            "{} (heartbeat {})",
            name_of(&state),
            format::ago(age.unwrap_or(0.0))
        );
        Cell::tone(
            word,
            if state == Lifecycle::Degraded {
                Tone::Warn
            } else {
                Tone::Good
            },
        )
    } else if let Some(age) = age {
        Cell::tone(
            format!("not running (last seen {})", format::ago(age)),
            Tone::Bad,
        )
    } else {
        Cell::tone("never ran on this machine", Tone::Quiet)
    };
    let manager_cell = match &manager {
        Ok(status) => Cell::plain(format!(
            "{}, {}",
            registration_word(&status.registration),
            run_word(status.run)
        )),
        Err(error) => Cell::tone(format!("unknown ({error})"), Tone::Warn),
    };
    let database_cell = match &database {
        Some(info) => Cell::plain(format!(
            "{}, schema {}",
            format::bytes(info.bytes as f64),
            info.schema
        )),
        None => Cell::tone("not created yet", Tone::Quiet),
    };
    let config_cell = match &config {
        Ok(_) if ctx.paths.config_file().is_file() => Cell::tone("valid", Tone::Good),
        Ok(_) => Cell::plain("no file, so every key has its default"),
        Err(error) => Cell::tone(format!("invalid ({error})"), Tone::Bad),
    };
    let (sync_cell, updates_cell) = match &config {
        Ok(config) => (
            if config.sync.remote.is_empty() {
                Cell::tone("not set up (`hostspire sync setup`)", Tone::Quiet)
            } else {
                Cell::plain("set up")
            },
            Cell::plain(match &available {
                Some(version) => format!(
                    "{}; version {version} is available",
                    name_of(&config.updates)
                ),
                None => name_of(&config.updates),
            }),
        ),
        Err(_) => (
            Cell::tone("unknown", Tone::Quiet),
            Cell::tone("unknown", Tone::Quiet),
        ),
    };

    let mut page = out.page();
    page.text(&format!("hostspire {}", daemon::VERSION));
    page.blank();
    page.fields(&[
        ("Service", daemon_cell),
        ("Registration", manager_cell),
        ("Database", database_cell),
        ("Configuration", config_cell),
        ("Synchronisation", sync_cell),
        ("Updates", updates_cell),
    ]);
    if !jobs.is_empty() {
        page.title(&if alive {
            "Jobs".to_owned()
        } else {
            "Jobs as the service last reported them".to_owned()
        });
        let mut table = Table::new(vec![
            Column::left("Job"),
            Column::left("State"),
            Column::left("Last success"),
            Column::right("Failures"),
            Column::left("Last error").flexible(),
        ]);
        for job in &jobs {
            let tone = match job.state {
                Lifecycle::Running => Tone::Good,
                Lifecycle::Degraded => Tone::Warn,
                Lifecycle::Starting | Lifecycle::Stopping | Lifecycle::Stopped => Tone::Quiet,
            };
            table.push(vec![
                Cell::plain(&job.name),
                Cell::tone(name_of(&job.state), tone),
                Cell::plain(
                    job.last_success
                        .map_or_else(|| "never".to_owned(), |at| clock.minutes(at)),
                ),
                Cell::plain(job.failures.to_string()),
                Cell::plain(job.last_error.as_deref().unwrap_or("-")),
            ]);
        }
        page.table(&table);
    }

    let installed = manager
        .as_ref()
        .is_ok_and(|status| status.registration != Registration::NotInstalled);
    if database.is_none() {
        notes.push(if installed {
            "The service is installed but has recorded nothing yet. It writes its first data within a minute of starting; run `hostspire service restart` if it does not."
                .to_owned()
        } else {
            NOTHING_RECORDED.to_owned()
        });
    }
    if let Ok(status) = &manager
        && let Some(hint) = service_hint(status, &ctx.paths)
        && database.is_some()
    {
        notes.push(hint);
    }
    if !alive && database.is_some() && manager.is_err() {
        notes.push(
            "The service is not running. Start it with `hostspire service start`, or record in this terminal with `hostspire run`."
                .to_owned(),
        );
    }
    for job in jobs.iter().filter(|job| job.failures > 0) {
        if let Some(error) = &job.last_error {
            notes.push(format!("The {} job is failing: {error}", job.name));
        }
    }
    if let Some(version) = &available {
        notes.push(format!(
            "Version {version} is available. Update with `cargo binstall hostspire`, or turn on `hostspire service install --auto-update`."
        ));
    }
    if let Err(error) = &config {
        notes.push(format!("The configuration cannot be used: {error}"));
    }

    let data = json!({
        "version": daemon::VERSION,
        "service": match &manager {
            Ok(status) => {
                let mut value = service_json(status);
                value["error"] = Value::Null;
                value
            }
            Err(error) => json!({
                "registration": Value::Null,
                "run": Value::Null,
                "program_exists": Value::Null,
                "error": error.to_string(),
            }),
        },
        "daemon": {
            "running": alive,
            "state": heartbeat.state.map(|(state, _)| name_of(&state)),
            "state_since": heartbeat.state.map(|(_, since)| format::utc(since)),
            "heartbeat_at": heartbeat.at.map(format::utc),
            "heartbeat_age_seconds": age,
        },
        "database": {
            "exists": database.is_some(),
            "bytes": database.as_ref().map(|info| info.bytes),
            "schema_version": database.as_ref().map(|info| info.schema),
        },
        "configuration": {
            "file_exists": ctx.paths.config_file().is_file(),
            "valid": config.is_ok(),
            "error": config.as_ref().err().map(ToString::to_string),
        },
        "synchronisation": {
            "configured": config.as_ref().is_ok_and(|config| !config.sync.remote.is_empty()),
        },
        "updates": {
            "mode": config.as_ref().ok().map(|config| name_of(&config.updates)),
            "available": available,
        },
        "jobs": serde_json::to_value(&jobs)?,
    });
    out.result("status", ctx.now, &data, &page, &notes)?;
    config.map(|_| ())
}
