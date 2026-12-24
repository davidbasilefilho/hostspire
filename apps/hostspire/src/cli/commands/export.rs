//! `hostspire export`: everything that is stored, as JSON or CSV, for a period, a program or a
//! metric.
//!
//! The database is walked once, one item at a time, and each item is written as soon as it is
//! read, so exporting years of readings never holds more than one session or one hour in memory.
//! Times are UTC, values are in the real unit of their metric, and a reading that was unavailable
//! is marked as such, never written as zero.
//!
//! JSON is the envelope of every command with the items in `data`. CSV is one table with the
//! columns of `COLUMNS`: each line says in `item` what it is, and the columns that do not apply
//! to it are empty.

use std::ops::ControlFlow;

use serde::Serialize;
use serde_json::Value;

use crate::cli::args::{ExportArgs, ExportFormat};
use crate::cli::commands::metric_named;
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::history::NOTHING_RECORDED;
use crate::cli::output::format::{name_of, utc};
use crate::cli::output::{self, Output};
use crate::cli::period::{self, Fallback};
use crate::cli::program::{self, Program};
use crate::store::{ReadFilter, Stored};

/// The columns of the CSV, in order.
const COLUMNS: [&str; 27] = [
    "item",
    "time_utc",
    "end_utc",
    "session",
    "program",
    "name",
    "kind",
    "state",
    "executable",
    "project",
    "foreground_seconds",
    "program_version",
    "driver_version",
    "system_version",
    "metric",
    "label",
    "unit",
    "value",
    "count",
    "sum",
    "min",
    "max",
    "p05",
    "p95",
    "severity",
    "source",
    "text",
];

/// An item of the JSON, with the unit of the metric that it measures.
#[derive(Serialize)]
struct Line<'a> {
    #[serde(flatten)]
    item: &'a Stored,
    #[serde(skip_serializing_if = "Option::is_none")]
    unit: Option<String>,
}

/// One line of the CSV under construction.
struct Row {
    cells: Vec<String>,
}

impl Row {
    /// A line of the kind `item`, with every other column empty.
    fn new(item: &str) -> Row {
        Row {
            cells: vec![String::new(); COLUMNS.len()],
        }
        .set("item", item)
    }

    /// Sets a column.
    fn set(mut self, column: &str, value: impl ToString) -> Row {
        if let Some(at) = COLUMNS.iter().position(|name| *name == column)
            && let Some(cell) = self.cells.get_mut(at)
        {
            *cell = value.to_string();
        }
        self
    }

    /// Sets a column when there is a value, and leaves it empty when there is none.
    fn set_some(self, column: &str, value: Option<impl ToString>) -> Row {
        match value {
            Some(value) => self.set(column, value),
            None => self,
        }
    }

    /// The line, with each value quoted when it needs to be.
    fn line(&self) -> String {
        self.cells
            .iter()
            .map(|cell| quoted(cell))
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// A value for CSV: quoted, with its quotes doubled, when it holds a comma, a quote or a line break.
fn quoted(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

/// The lines of an inventory: one for each value, named by its path such as `gpus.0.name`. A part
/// that is not known has `unavailable` as its state, and an empty list says `empty`.
fn inventory_rows(out: &mut Output, at: &str, path: &str, value: &Value) -> Result<(), CliError> {
    let child = |key: &str| {
        if path.is_empty() {
            key.to_owned()
        } else {
            format!("{path}.{key}")
        }
    };
    let row = || Row::new("inventory").set("time_utc", at).set("name", path);
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (key, inner) in map {
                inventory_rows(out, at, &child(key), inner)?;
            }
            Ok(())
        }
        Value::Array(items) if !items.is_empty() => {
            for (index, inner) in items.iter().enumerate() {
                inventory_rows(out, at, &child(&index.to_string()), inner)?;
            }
            Ok(())
        }
        Value::Object(_) | Value::Array(_) => out.line(&row().set("state", "empty").line()),
        Value::Null => out.line(&row().set("state", "unavailable").line()),
        Value::String(text) => out.line(&row().set("text", text).line()),
        other => out.line(&row().set("text", other).line()),
    }
}

/// Writes the CSV lines of one item.
fn write_csv(out: &mut Output, item: &Stored) -> Result<(), CliError> {
    match item {
        Stored::Reading {
            metric,
            label,
            at,
            value,
        } => out.line(
            &Row::new("reading")
                .set("time_utc", utc(*at))
                .set("metric", metric.name())
                .set_some("label", label.as_deref())
                .set("unit", name_of(&metric.unit()))
                .set("value", value)
                .line(),
        ),
        Stored::Minute {
            metric,
            label,
            minute,
            stats,
        } => out.line(
            &Row::new("minute")
                .set("time_utc", utc(*minute))
                .set("metric", metric.name())
                .set_some("label", label.as_deref())
                .set("unit", name_of(&metric.unit()))
                .set("count", stats.count)
                .set("sum", stats.sum)
                .set("min", stats.min)
                .set("max", stats.max)
                .line(),
        ),
        Stored::Session(record) => {
            let (session, detail) = (&record.session, &record.detail);
            let base = |item: &str| {
                Row::new(item)
                    .set("time_utc", utc(session.started_at))
                    .set("session", session.id)
                    .set("program", &detail.program)
            };
            out.line(
                &base("session")
                    .set_some("end_utc", session.ended_at.map(utc))
                    .set("name", &session.activity.name)
                    .set("kind", name_of(&session.activity.kind))
                    .set("state", name_of(&session.outcome))
                    .set("executable", &session.activity.executable)
                    .set_some("project", session.activity.project.as_deref())
                    .set("foreground_seconds", detail.foreground_seconds)
                    .set_some("program_version", detail.program_version.as_deref())
                    .set_some("driver_version", detail.driver_version.as_deref())
                    .set_some("system_version", detail.system_version.as_deref())
                    .line(),
            )?;
            for series in &session.stats {
                out.line(
                    &base("session_stat")
                        .set("metric", series.metric.name())
                        .set_some("label", series.label.as_deref())
                        .set("unit", name_of(&series.metric.unit()))
                        .set("count", series.stats.count)
                        .set("sum", series.stats.sum)
                        .set("min", series.stats.min)
                        .set("max", series.stats.max)
                        .set_some("p05", series.p05)
                        .set_some("p95", series.p95)
                        .line(),
                )?;
                if let Some(front) = &series.foreground {
                    out.line(
                        &base("session_stat_foreground")
                            .set("metric", series.metric.name())
                            .set_some("label", series.label.as_deref())
                            .set("unit", name_of(&series.metric.unit()))
                            .set("count", front.stats.count)
                            .set("sum", front.stats.sum)
                            .set("min", front.stats.min)
                            .set("max", front.stats.max)
                            .set_some("p05", front.p05)
                            .set_some("p95", front.p95)
                            .line(),
                    )?;
                }
            }
            if let Some(series) = &detail.series {
                for track in &series.tracks {
                    for index in 0..track.values.len() {
                        let point = Row::new("session_point")
                            .set("time_utc", utc(series.time_of(index)))
                            .set("session", session.id)
                            .set("program", &detail.program)
                            .set("metric", track.metric.name())
                            .set_some("label", track.label.as_deref())
                            .set("unit", name_of(&track.metric.unit()));
                        out.line(
                            &match track.reading(index) {
                                Some(value) => point.set("value", value),
                                None => point.set("state", "unavailable"),
                            }
                            .line(),
                        )?;
                    }
                }
            }
            Ok(())
        }
        Stored::Event(event) => out.line(
            &Row::new("event")
                .set("time_utc", utc(event.at))
                .set_some("session", event.session)
                .set("kind", name_of(&event.kind))
                .set("severity", name_of(&event.severity))
                .set("source", &event.source)
                .set("text", &event.summary)
                .set_some("executable", event.executable.as_deref())
                .line(),
        ),
        Stored::Inventory { at, inventory } => {
            inventory_rows(out, &utc(*at), "", &serde_json::to_value(&**inventory)?)
        }
    }
}

/// Writes one item of the JSON.
fn write_json(out: &mut Output, written: u64, item: &Stored) -> Result<(), CliError> {
    let unit = match item {
        Stored::Reading { metric, .. } | Stored::Minute { metric, .. } => {
            Some(name_of(&metric.unit()))
        }
        _ => None,
    };
    out.array_item(written == 0, &Line { item, unit })
}

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Usage`] for a period, metric or program name that cannot be used or `--json` with
/// `--format csv`, [`CliError::Missing`] for a program without sessions, [`CliError::Store`] when
/// the database cannot be read, and [`CliError::Closed`] when the reader of the output goes away,
/// which ends the command quietly.
pub fn run(ctx: &Context, args: &ExportArgs, out: &mut Output) -> Result<(), CliError> {
    let csv = args.format == ExportFormat::Csv;
    if csv && out.json() {
        return Err(CliError::usage(
            "--json and --format csv ask for different formats",
            "leave one of them out",
        ));
    }
    let span = period::resolve(&args.period, Fallback::Whole, ctx.now, out.clock())?;
    let metric = args.metric.as_deref().map(metric_named).transpose()?;
    let store = ctx.read_store()?;
    let program = match &args.app {
        Some(app) => {
            let known: Vec<Program> = match &store {
                Some(store) => store
                    .programs(None)?
                    .into_iter()
                    .map(|totals| Program {
                        key: totals.program,
                        name: totals.name,
                        kind: totals.kind,
                    })
                    .collect(),
                None => Vec::new(),
            };
            Some(program::resolve_or_ask(ctx, &known, app)?.key)
        }
        None => None,
    };
    let filter = ReadFilter { metric, program };
    // A database that cannot be used fails here, before any of the result is written, so that a
    // script never receives the start of a result that is followed by nothing.
    if let Some(store) = &store {
        store.schema_version()?;
    }

    if csv {
        out.line(&COLUMNS.join(","))?;
    } else {
        out.begin_array("export", ctx.now)?;
    }
    let mut written = 0_u64;
    let mut skipped = 0;
    let mut failure: Option<CliError> = None;
    if let Some(store) = &store {
        skipped = store.read(span.period, &filter, |item| {
            let result = if csv {
                write_csv(out, &item)
            } else {
                write_json(out, written, &item)
            };
            match result {
                Ok(()) => {
                    written += 1;
                    ControlFlow::Continue(())
                }
                Err(error) => {
                    failure = Some(error);
                    ControlFlow::Break(())
                }
            }
        })?;
    }
    if let Some(error) = failure {
        return Err(error);
    }

    let mut notes: Vec<String> = Vec::new();
    if store.is_none() {
        notes.push(NOTHING_RECORDED.to_owned());
    }
    if skipped > 0 {
        notes.push(format!(
            "{skipped} entries were written by a newer version of hostspire and are left out."
        ));
    }
    if csv {
        out.flush()?;
        for note in &notes {
            output::note(note);
        }
        Ok(())
    } else {
        out.end_array(written, &notes)
    }
}
