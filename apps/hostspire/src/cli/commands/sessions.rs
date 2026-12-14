//! `hostspire sessions`: the sessions of games, builds and applications, or with `--app` the whole
//! history of one program.

use serde_json::{Value, json};

use crate::cli::args::SessionsArgs;
use crate::cli::commands::metric_named;
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::history::{self, Timed};
use crate::cli::output::format::{self, name_of};
use crate::cli::output::{Cell, Column, Output, Table, Tone};
use crate::cli::period::{self, Fallback};
use crate::cli::program::{self, Overview};
use crate::model::{Metric, SessionOutcome};

/// How many sessions a person sees when they give no limit; a script sees all of them.
const SHOWN: usize = 20;

/// The metric whose mean fills the last column when the person names none: what a game is judged
/// by, then what the program itself used, then the machine.
const PREFERRED: [Metric; 3] = [Metric::FrameRate, Metric::ProcessCpu, Metric::CpuUtil];

/// How a session ended, as a word with its tone.
fn outcome_cell(outcome: SessionOutcome) -> Cell {
    match outcome {
        SessionOutcome::Ended => Cell::plain("ended"),
        SessionOutcome::Crashed => Cell::tone("crashed", Tone::Bad),
        SessionOutcome::Interrupted => Cell::tone("cut short", Tone::Warn),
        SessionOutcome::Open => Cell::tone("running", Tone::Good),
    }
}

/// A session as JSON: everything stored about it, and how long it lasted.
fn session_json(row: &Timed) -> Result<Value, CliError> {
    let mut value = serde_json::to_value(&row.record)?;
    if let Value::Object(fields) = &mut value {
        fields.insert("seconds".to_owned(), json!(row.seconds));
    }
    Ok(value)
}

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Usage`] for a period, metric or machine that cannot be read or a program name that
/// fits several programs, [`CliError::Missing`] for a program without sessions, and the errors of
/// reading the history.
pub fn run(ctx: &Context, args: &SessionsArgs, out: &mut Output) -> Result<(), CliError> {
    let (style, clock) = (out.style(), out.clock());
    let fallback = if args.app.is_some() {
        Fallback::Whole
    } else {
        Fallback::Days(7)
    };
    let span = period::resolve(&args.period, fallback, ctx.now, clock)?;
    let wanted = args.metric.as_deref().map(metric_named).transpose()?;
    let source = history::open(ctx, &args.machine)?;
    let all = source.sessions(span.period)?;
    let mut notes = source.notes(ctx.now);

    let mut page = out.page();
    let mut overview: Option<Overview> = None;
    let rows: Vec<&Timed> = match &args.app {
        Some(app) => {
            let program = program::resolve_or_ask(ctx, &program::programs(&all), app)?;
            let rows: Vec<&Timed> = all
                .iter()
                .filter(|row| row.record.detail.program == program.key)
                .collect();
            overview = Overview::of(program, &rows);
            rows
        }
        None => all.iter().collect(),
    };
    if let Some(overview) = &overview {
        overview.render(&mut page, &style, clock);
    }

    let column = wanted.or_else(|| {
        let measured = program::measured_metrics(&rows);
        PREFERRED
            .into_iter()
            .find(|metric| measured.contains(metric))
    });
    if let Some(metric) = wanted
        && !rows.is_empty()
        && rows
            .iter()
            .all(|row| program::pick(&row.record.session.stats, metric).is_none())
    {
        notes.push(format!(
            "No listed session has readings of {}; its column shows `-`.",
            metric.name()
        ));
    }

    notes.extend(program::frame_rate_note(&rows));
    let limit = args
        .limit
        .unwrap_or(if out.json() { usize::MAX } else { SHOWN });
    let hidden = rows.len().saturating_sub(limit);
    let shown = &rows[hidden..];
    let single = overview.is_some();

    page.title(if single {
        "Sessions"
    } else {
        "Sessions of every program"
    });
    page.text(&format!(
        "{}; times are {}.",
        span.describe(clock),
        clock.label()
    ));
    if shown.is_empty() {
        page.blank();
        page.text("No sessions in this period.");
    } else {
        let mut columns = vec![
            Column::left("Started"),
            Column::right("Length"),
            Column::right("Foreground"),
        ];
        if !single {
            columns.push(Column::left("Program").flexible());
            columns.push(Column::left("Kind"));
        }
        columns.push(Column::left("Outcome"));
        if single {
            columns.push(Column::left("Version").flexible());
        }
        if let Some(metric) = column {
            columns.push(Column::right(format!("{} (mean)", metric.name())));
        }
        let mut table = Table::new(columns);
        let mut missing = false;
        let mut in_front = false;
        for row in shown {
            let session = &row.record.session;
            let mut cells = vec![
                Cell::plain(clock.minutes(session.started_at)),
                Cell::plain(format::duration(row.seconds)),
                Cell::plain(format::duration(
                    row.record.detail.foreground_seconds as f64,
                )),
            ];
            if !single {
                cells.push(Cell::plain(&session.activity.name));
                cells.push(Cell::plain(name_of(&session.activity.kind)));
            }
            cells.push(outcome_cell(session.outcome));
            if single {
                cells.push(Cell::plain(
                    row.record.detail.program_version.as_deref().unwrap_or("-"),
                ));
            }
            if let Some(metric) = column {
                let reading = program::pick(&session.stats, metric).and_then(|series| {
                    Some((program::mean(series.judged().stats)?, series.label.as_ref()))
                });
                missing |= reading.is_none();
                in_front |= program::pick(&session.stats, metric)
                    .is_some_and(|series| series.foreground.is_some());
                cells.push(match reading {
                    Some((mean, None)) => Cell::plain(format::reading(&style, metric, mean)),
                    // One core or one disk of several is not the metric of the machine.
                    Some((mean, Some(label))) => Cell::plain(format!(
                        "{} ({label})",
                        format::reading(&style, metric, mean)
                    )),
                    None => Cell::tone("-", Tone::Quiet),
                });
            }
            table.push(cells);
        }
        page.blank();
        page.table(&table);
        if in_front {
            page.blank();
            page.text("The mean of a game covers the time it was in the foreground.");
        }
        if missing {
            page.blank();
            page.text("`-` means the session has no reading of that metric: it could not be read then. It is not zero.");
        }
    }
    if hidden > 0 {
        notes.push(format!(
            "Showing the newest {} of {} sessions; use --limit N or --json to see more.",
            shown.len(),
            rows.len()
        ));
    }

    let listed = shown
        .iter()
        .map(|row| session_json(row))
        .collect::<Result<Vec<_>, _>>()?;
    let data = json!({
        "period": span.to_json(),
        "program": overview.as_ref().map(|overview| overview.program.to_json()),
        "overview": overview.as_ref().map(Overview::to_json),
        "total_sessions": rows.len(),
        "sessions": listed,
    });
    out.result("sessions", ctx.now, &data, &page, &notes)
}
