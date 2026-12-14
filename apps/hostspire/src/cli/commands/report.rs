//! `hostspire report`: two periods side by side, or with `--app` one program across its sessions.
//!
//! A reading that a period does not have is shown as `no readings` and its change as `-`: it is
//! never counted as zero, so a sensor that was not readable cannot look like a drop.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};

use crate::cli::args::ReportArgs;
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::history::{self, Timed};
use crate::cli::output::format::{self, Clock, name_of, series_name, utc};
use crate::cli::output::{Cell, Column, Output, Page, Style, Table, Tone};
use crate::cli::period::{in_range, parse_duration, parse_range, parse_when, whole};
use crate::cli::program::{self, Change, Overview};
use crate::model::{ActivityKind, EventKind, Metric, SeriesStats, SessionOutcome, Stats};
use crate::store::{Period, PeriodSummary};

/// The readings of a series in the first and in the second period.
type Pairs = BTreeMap<(Metric, Option<String>), (Option<Stats>, Option<Stats>)>;

/// Adds the statistics of a series to one side of the comparison.
fn add(pairs: &mut Pairs, series: &SeriesStats, second: bool) {
    let entry = pairs
        .entry((series.metric, series.label.clone()))
        .or_default();
    let slot = if second { &mut entry.1 } else { &mut entry.0 };
    let stats = series.judged().stats;
    match slot {
        Some(merged) => merged.merge(&stats),
        none => *none = Some(stats),
    }
}

/// Count, mean, minimum and maximum of some readings, or null when there are none.
fn stats_json(stats: Option<Stats>) -> Value {
    match stats.filter(|stats| program::mean(*stats).is_some()) {
        Some(stats) => json!({
            "count": stats.count,
            "mean": stats.mean(),
            "min": stats.min,
            "max": stats.max,
        }),
        None => Value::Null,
    }
}

/// The two periods to compare.
fn periods(
    args: &ReportArgs,
    now: OffsetDateTime,
    clock: Clock,
) -> Result<(Period, Period), CliError> {
    if let Some(around) = &args.around {
        let at = parse_when(around, now, clock)?;
        let window = match &args.window {
            Some(text) => parse_duration(text)?,
            None => Duration::days(7),
        };
        if window <= Duration::ZERO {
            return Err(CliError::usage(
                "the window is empty",
                "give a length such as 3d or 12h",
            ));
        }
        let start = in_range(at.checked_sub(window))?;
        let end = in_range(at.checked_add(window))?;
        return Ok((Period::new(start, at)?, Period::new(at, end)?));
    }
    match (&args.first, &args.second) {
        (Some(first), Some(second)) => Ok((
            parse_range(first, now, clock)?,
            parse_range(second, now, clock)?,
        )),
        _ => {
            // The last 7 days against the 7 before them; the minute that is running counts.
            let week = Duration::days(7);
            Ok((
                Period::new(now - week * 2, now - week)?,
                Period::new(now - week, now + Duration::minutes(1))?,
            ))
        }
    }
}

/// How many minutes of the period have passed, which is how many could have data.
fn expected_minutes(period: Period, now: OffsetDateTime) -> i64 {
    (period.end.min(now) - period.start).whole_minutes().max(0)
}

/// The rows of the readings table for text, and its entries for JSON.
fn readings(style: &Style, pairs: &Pairs) -> (Table, Vec<Value>, bool) {
    let mut table = Table::new(vec![
        Column::left("Reading").flexible(),
        Column::right("First period"),
        Column::right("Second period"),
        Column::right("Change"),
        Column::right("%"),
    ]);
    let mut entries = Vec::new();
    let mut missing = false;
    for ((metric, label), (first, second)) in pairs {
        let metric = *metric;
        let change = Change::of_means(*first, *second);
        let (delta, percent) = Change::json(change);
        entries.push(json!({
            "metric": metric.name(),
            "label": label,
            "unit": name_of(&metric.unit()),
            "first": stats_json(*first),
            "second": stats_json(*second),
            "change": delta,
            "change_percent": percent,
        }));
        // One reading for every core would bury the rest.
        if matches!(metric, Metric::CpuCoreUtil | Metric::CpuCoreClock) {
            continue;
        }
        let mut side = |stats: &Option<Stats>| match stats.and_then(program::mean) {
            Some(mean) => Cell::plain(format::reading(style, metric, mean)),
            None => {
                missing = true;
                Cell::tone("no readings", Tone::Quiet)
            }
        };
        let (before, after) = (side(first), side(second));
        table.push(vec![
            Cell::plain(series_name(metric, label.as_deref())),
            before,
            after,
            change.map_or_else(
                || Cell::plain("-"),
                |change| Cell::plain(format::change(style, metric, change.delta)),
            ),
            Cell::plain(
                change
                    .and_then(|change| change.percent)
                    .map_or_else(|| "-".to_owned(), format::percent),
            ),
        ]);
    }
    (table, entries, missing)
}

/// Says what `no readings` means, once, under a table that has it.
fn legend(page: &mut Page) {
    page.blank();
    page.text(
        "`no readings` means the period has none of that reading: it could not be read then, or nothing was recorded. It is not zero, and no change is told.",
    );
}

/// The periods of a comparison of the whole machine, one row each.
fn periods_table(
    clock: Clock,
    now: OffsetDateTime,
    rows: [(&str, &PeriodSummary); 2],
) -> (Table, Vec<Value>) {
    let mut table = Table::new(vec![
        Column::left("Period"),
        Column::left("From"),
        Column::left("Until"),
        Column::right("Data"),
        Column::right("Sessions"),
        Column::right("Time in sessions"),
        Column::right("Crashed"),
        Column::right("Events"),
    ]);
    let mut entries = Vec::new();
    for (name, summary) in rows {
        let expected = expected_minutes(summary.period, now);
        let sessions: u64 = summary.sessions.iter().map(|totals| totals.sessions).sum();
        let seconds: f64 = summary.sessions.iter().map(|totals| totals.seconds).sum();
        let crashed: u64 = summary.sessions.iter().map(|totals| totals.crashed).sum();
        let events: u64 = summary.events.iter().map(|totals| totals.count).sum();
        let minutes = i64::try_from(summary.minutes).unwrap_or(i64::MAX);
        table.push(vec![
            Cell::plain(name),
            Cell::plain(clock.minutes(summary.period.start)),
            Cell::plain(clock.minutes(summary.period.end.min(now))),
            Cell::plain(format!(
                "{} of {}",
                format::duration((minutes * 60) as f64),
                format::duration((expected * 60) as f64)
            )),
            Cell::plain(sessions.to_string()),
            Cell::plain(format::duration(seconds)),
            Cell::tone(
                crashed.to_string(),
                if crashed > 0 { Tone::Bad } else { Tone::Quiet },
            ),
            Cell::plain(events.to_string()),
        ]);
        entries.push(json!({
            "name": name,
            "start": utc(summary.period.start),
            "end": utc(summary.period.end),
            "minutes_with_data": summary.minutes,
            "minutes_expected": expected,
            "sessions": summary.sessions,
            "events": summary.events,
        }));
    }
    (table, entries)
}

/// Compares two periods of the whole machine.
fn machine(
    ctx: &Context,
    args: &ReportArgs,
    out: &mut Output,
    first: Period,
    second: Period,
) -> Result<(), CliError> {
    let (style, clock) = (out.style(), out.clock());
    let source = history::open(ctx, &args.machine)?;
    let (before, after) = source.pair(first, second)?;
    let mut notes = source.notes(ctx.now);
    for (name, summary) in [("first", &before), ("second", &after)] {
        if summary.minutes == 0 {
            notes.push(format!(
                "The {name} period has no data, so there is nothing to compare it with."
            ));
        }
    }

    let mut pairs = Pairs::new();
    before
        .series
        .iter()
        .for_each(|series| add(&mut pairs, series, false));
    after
        .series
        .iter()
        .for_each(|series| add(&mut pairs, series, true));

    let mut page = out.page();
    page.title("Report");
    page.text(&format!("Times are {}.", clock.label()));
    let (table, periods) = periods_table(clock, ctx.now, [("First", &before), ("Second", &after)]);
    page.blank();
    page.table(&table);

    let mut kinds: Vec<EventKind> = before
        .events
        .iter()
        .chain(&after.events)
        .map(|totals| totals.kind)
        .collect();
    kinds.sort_by_key(name_of);
    kinds.dedup();
    let count = |summary: &PeriodSummary, kind: EventKind| {
        summary
            .events
            .iter()
            .find(|totals| totals.kind == kind)
            .map_or(0, |totals| totals.count)
    };
    if !kinds.is_empty() {
        let mut table = Table::new(vec![
            Column::left("Event"),
            Column::right("First period"),
            Column::right("Second period"),
        ]);
        for kind in kinds {
            table.push(vec![
                Cell::plain(name_of(&kind)),
                Cell::plain(count(&before, kind).to_string()),
                Cell::plain(count(&after, kind).to_string()),
            ]);
        }
        page.title("Events");
        page.table(&table);
    }

    let (table, entries, missing) = readings(&style, &pairs);
    if pairs.is_empty() {
        page.title("Readings");
        page.text("Neither period has readings.");
    } else {
        page.title("Readings (mean of each period)");
        page.table(&table);
        if missing {
            legend(&mut page);
        }
    }
    let data = json!({ "periods": periods, "readings": entries });
    out.result("report", ctx.now, &data, &page, &notes)
}

/// Follows one program across its whole history and compares two periods of it.
fn program_report(
    ctx: &Context,
    args: &ReportArgs,
    out: &mut Output,
    app: &str,
    first: Period,
    second: Period,
) -> Result<(), CliError> {
    let (style, clock) = (out.style(), out.clock());
    let source = history::open(ctx, &args.machine)?;
    let all = source.sessions(whole(ctx.now))?;
    let mut notes = source.notes(ctx.now);
    let found = program::resolve_or_ask(ctx, &program::programs(&all), app)?;
    let rows: Vec<&Timed> = all
        .iter()
        .filter(|row| row.record.detail.program == found.key)
        .collect();
    notes.extend(program::frame_rate_note(&rows));
    let overview = Overview::of(found, &rows);

    let mut page = out.page();
    if let Some(overview) = &overview {
        overview.render(&mut page, &style, clock);
    }

    let mut pairs = Pairs::new();
    let mut table = Table::new(vec![
        Column::left("Period"),
        Column::left("From"),
        Column::left("Until"),
        Column::right("Sessions"),
        Column::right("Time"),
        Column::right("Crashed"),
    ]);
    let mut entries = Vec::new();
    for (name, period, is_second) in [("First", first, false), ("Second", second, true)] {
        let inside: Vec<&&Timed> = rows
            .iter()
            .filter(|row| {
                let started = row.record.session.started_at;
                started >= period.start && started < period.end
            })
            .collect();
        let seconds: f64 = inside.iter().map(|row| row.seconds).sum();
        let crashed = inside
            .iter()
            .filter(|row| row.record.session.outcome == SessionOutcome::Crashed)
            .count();
        for row in &inside {
            for series in &row.record.session.stats {
                add(&mut pairs, series, is_second);
            }
        }
        table.push(vec![
            Cell::plain(name),
            Cell::plain(clock.minutes(period.start)),
            Cell::plain(clock.minutes(period.end.min(ctx.now))),
            Cell::plain(inside.len().to_string()),
            Cell::plain(format::duration(seconds)),
            Cell::tone(
                crashed.to_string(),
                if crashed > 0 { Tone::Bad } else { Tone::Quiet },
            ),
        ]);
        entries.push(json!({
            "name": name,
            "start": utc(period.start),
            "end": utc(period.end),
            "sessions": inside.len(),
            "seconds": seconds,
            "crashed": crashed,
        }));
    }
    page.title("The two periods");
    page.text(&format!("Times are {}.", clock.label()));
    page.blank();
    page.table(&table);
    let (readings_table, readings_entries, missing) = readings(&style, &pairs);
    if pairs.is_empty() {
        page.blank();
        page.text("Neither period has sessions with readings.");
    } else {
        page.title(
            if overview
                .as_ref()
                .is_some_and(|overview| overview.program.kind == ActivityKind::Game)
            {
                "Readings (mean over the time in front in the sessions of each period)"
            } else {
                "Readings (mean over every reading of the sessions of each period)"
            },
        );
        page.table(&readings_table);
        if missing {
            legend(&mut page);
        }
    }
    let data = json!({
        "program": overview.as_ref().map(|overview| overview.program.to_json()),
        "overview": overview.as_ref().map(Overview::to_json),
        "periods": entries,
        "readings": readings_entries,
    });
    out.result("report", ctx.now, &data, &page, &notes)
}

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Usage`] for periods, a window, a machine or a program name that cannot be used,
/// [`CliError::Missing`] for a program without sessions, and the errors of reading the history.
pub fn run(ctx: &Context, args: &ReportArgs, out: &mut Output) -> Result<(), CliError> {
    let (first, second) = periods(args, ctx.now, out.clock())?;
    match &args.app {
        Some(app) => program_report(ctx, args, out, app, first, second),
        None => machine(ctx, args, out, first, second),
    }
}
