//! `hostspire doctor`: which sources work on this machine, and why the others do not.
//!
//! It reads the machine itself, so it answers whether or not the service runs. A source that does
//! not work is a finding, not a failure: its readings are left out of the data, never recorded as
//! zero. Only a configuration or a database that cannot be used makes the command fail, after
//! everything has been shown.

use std::thread;
use std::time::Duration;

use serde_json::json;
use time::OffsetDateTime;

use crate::cli::commands::status::{registration_word, run_word, service_hint};
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::output::{self, Cell, Column, Output, Table, Tone};
use crate::collect::stability::{Cursor, StabilityConfig, StabilityReader};
use crate::collect::{Availability, Collector, CollectorConfig, Redactor};
use crate::daemon;
use crate::service;

/// How a check came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Health {
    /// It works.
    Ok,
    /// It is not running or not created, which is not a fault.
    Inactive,
    /// The system could not be asked.
    Unknown,
    /// It does not work and needs a person.
    Problem,
}

impl Health {
    fn word(self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Inactive => "inactive",
            Health::Unknown => "unknown",
            Health::Problem => "problem",
        }
    }

    fn tone(self) -> Tone {
        match self {
            Health::Ok => Tone::Good,
            Health::Inactive => Tone::Quiet,
            Health::Unknown => Tone::Warn,
            Health::Problem => Tone::Bad,
        }
    }
}

/// One thing that hostspire needs besides the sources of readings.
struct Check {
    name: &'static str,
    health: Health,
    detail: String,
}

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Config`] or [`CliError::Store`] when the configuration or the database cannot be
/// used, after the report has been written.
pub fn run(ctx: &Context, out: &mut Output) -> Result<(), CliError> {
    output::note("Checking the sources of this machine; this takes a few seconds.");
    let mut failure: Option<CliError> = None;
    let mut notes = Vec::new();
    let mut checks = Vec::new();

    let config = ctx.config();
    let mut collector_config = config.as_ref().map_or_else(
        |_| CollectorConfig::default(),
        |config| config.collector_config(),
    );
    checks.push(match config {
        Ok(_) => Check {
            name: "configuration",
            health: Health::Ok,
            detail: if ctx.paths.config_file().is_file() {
                "the file is valid".to_owned()
            } else {
                "no file, so every key has its default".to_owned()
            },
        },
        Err(error) => {
            let detail = error.to_string();
            failure = Some(error);
            Check {
                name: "configuration",
                health: Health::Problem,
                detail,
            }
        }
    });

    checks.push(match ctx.read_store() {
        Ok(Some(store)) => match store.schema_version() {
            Ok(schema) => Check {
                name: "database",
                health: Health::Ok,
                detail: format!("readable, schema {schema}"),
            },
            Err(error) => Check {
                name: "database",
                health: Health::Problem,
                detail: error.to_string(),
            },
        },
        Ok(None) => Check {
            name: "database",
            health: Health::Inactive,
            detail: "not created yet; the service creates it when it first runs".to_owned(),
        },
        Err(error) => {
            let detail = error.to_string();
            failure = failure.or(Some(error));
            Check {
                name: "database",
                health: Health::Problem,
                detail,
            }
        }
    });

    checks.push(match service::status(&ctx.paths) {
        Ok(status) => {
            let hint = service_hint(&status, &ctx.paths);
            let health = if hint.is_none() {
                Health::Ok
            } else {
                Health::Inactive
            };
            notes.extend(hint);
            Check {
                name: "service",
                health,
                detail: format!(
                    "{}, {}",
                    registration_word(&status.registration),
                    run_word(status.run)
                ),
            }
        }
        Err(error) => Check {
            name: "service",
            health: Health::Unknown,
            detail: error.to_string(),
        },
    });

    // Read the machine twice, a second apart: rates need two readings.
    collector_config.sampler.fps_helper = daemon::frame_rate_helper();
    let mut collector = Collector::new(collector_config);
    let mut report = collector.inventory().report;
    let _ = collector.tick(OffsetDateTime::now_utc());
    thread::sleep(Duration::from_secs(1));
    report.merge(collector.tick(OffsetDateTime::now_utc()).report);
    let logs = StabilityReader::new(Redactor::for_this_machine(), StabilityConfig::default())
        .read(&Cursor::new(), ctx.now);
    report.merge(logs.report);

    let mut page = out.page();
    page.title("Checks");
    let mut table = Table::new(vec![
        Column::left("Check"),
        Column::left("State"),
        Column::left("Detail").flexible(),
    ]);
    for check in &checks {
        table.push(vec![
            Cell::plain(check.name),
            Cell::tone(check.health.word(), check.health.tone()),
            Cell::plain(&check.detail),
        ]);
    }
    page.table(&table);

    page.title("Sources of readings");
    let mut table = Table::new(vec![
        Column::left("Source"),
        Column::left("State"),
        Column::left("Provides, or why it does not work").flexible(),
    ]);
    let mut sources = Vec::new();
    let mut unavailable = 0_usize;
    for line in report.lines() {
        let provides: Vec<&str> = line.provides.iter().map(|metric| metric.name()).collect();
        let (state, tone, detail, reason) = match &line.availability {
            Availability::Working => ("working", Tone::Good, provides.join(", "), None),
            Availability::Unavailable { reason } => {
                unavailable += 1;
                (
                    "unavailable",
                    Tone::Warn,
                    reason.clone(),
                    Some(reason.clone()),
                )
            }
        };
        table.push(vec![
            Cell::plain(&line.name),
            Cell::tone(state, tone),
            Cell::plain(detail),
        ]);
        sources.push(json!({
            "name": line.name,
            "state": state,
            "provides": provides,
            "reason": reason,
        }));
    }
    page.table(&table);

    if unavailable > 0 {
        notes.push(
            "A source that is unavailable is left out of the data: its readings are never recorded as zero."
                .to_owned(),
        );
    }
    let data = json!({
        "checks": checks
            .iter()
            .map(|check| json!({
                "name": check.name,
                "state": check.health.word(),
                "detail": check.detail,
            }))
            .collect::<Vec<_>>(),
        "sources": sources,
    });
    out.result("doctor", ctx.now, &data, &page, &notes)?;
    failure.map_or(Ok(()), Err)
}
