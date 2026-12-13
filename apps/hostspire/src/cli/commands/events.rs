//! `hostspire events`: crashes, hangs, hardware errors, changes and markers.

use serde_json::json;

use crate::cli::args::EventsArgs;
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::history;
use crate::cli::output::format::name_of;
use crate::cli::output::{Cell, Column, Output, Table, Tone};
use crate::cli::period::{self, Fallback};
use crate::model::Severity;

/// How many events a person sees when they give no limit; a script sees all of them.
const SHOWN: usize = 50;

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Usage`] for a period that cannot be read, and the errors of reading the history.
pub fn run(ctx: &Context, args: &EventsArgs, out: &mut Output) -> Result<(), CliError> {
    let clock = out.clock();
    let span = period::resolve(&args.period, Fallback::Days(7), ctx.now, clock)?;
    let source = history::open(ctx, args.machine.as_deref())?;
    let events = source.events(span.period)?;
    let mut notes = source.notes(ctx.now);

    let limit = args
        .limit
        .unwrap_or(if out.json() { usize::MAX } else { SHOWN });
    let hidden = events.len().saturating_sub(limit);
    let shown = &events[hidden..];

    let mut page = out.page();
    page.title("Events");
    page.text(&format!(
        "{}; times are {}.",
        span.describe(clock),
        clock.label()
    ));
    if shown.is_empty() {
        page.blank();
        page.text("No events in this period.");
    } else {
        let mut table = Table::new(vec![
            Column::left("When"),
            Column::left("Severity"),
            Column::left("Kind"),
            Column::left("Summary").flexible(),
            Column::left("Program"),
        ]);
        for event in shown {
            let tone = match event.severity {
                Severity::Info => Tone::Quiet,
                Severity::Warning => Tone::Warn,
                Severity::Error | Severity::Critical => Tone::Bad,
            };
            table.push(vec![
                Cell::plain(clock.minutes(event.at)),
                Cell::tone(name_of(&event.severity), tone),
                Cell::plain(name_of(&event.kind)),
                Cell::plain(&event.summary),
                Cell::plain(event.executable.as_deref().unwrap_or("-")),
            ]);
        }
        page.blank();
        page.table(&table);
    }
    if hidden > 0 {
        notes.push(format!(
            "Showing the newest {} of {} events; use --limit N or --json to see more.",
            shown.len(),
            events.len()
        ));
    }
    let data = json!({
        "period": span.to_json(),
        "total": events.len(),
        "events": serde_json::to_value(shown)?,
    });
    out.result("events", ctx.now, &data, &page, &notes)
}
