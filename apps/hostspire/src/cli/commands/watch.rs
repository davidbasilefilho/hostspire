//! `hostspire watch`: live readings of this machine, one line each interval.
//!
//! It reads the machine itself and so works whether or not the service runs. A reading that is
//! not available is shown as `-` and listed once with its reason, never as zero. With `--json`
//! every interval is one envelope on one line.

use std::thread;
use std::time::Duration;

use serde_json::json;
use time::OffsetDateTime;

use crate::cli::args::WatchArgs;
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::output::format::{self, name_of};
use crate::cli::output::{self, Output, pad_left};
use crate::collect::{Availability, Collected, Collector};
use crate::model::{Metric, Reading};

/// The readings of the stream, with the header of each and the width of its column. All together
/// they fit 80 columns.
const COLUMNS: [(&str, Metric, usize); 7] = [
    ("CPU", Metric::CpuUtil, 7),
    ("CPU clock", Metric::CpuClock, 9),
    ("CPU temp", Metric::CpuTemp, 8),
    ("Memory", Metric::MemUsed, 8),
    ("GPU", Metric::GpuUtil, 7),
    ("GPU temp", Metric::GpuTemp, 8),
    ("GPU power", Metric::GpuPower, 9),
];

/// The value of `metric`, the unlabelled one when there is one.
fn value_of(readings: &[Reading], metric: Metric) -> Option<f64> {
    readings
        .iter()
        .find(|reading| reading.metric == metric && reading.label.is_none())
        .or_else(|| readings.iter().find(|reading| reading.metric == metric))
        .map(|reading| reading.value)
}

/// The readings that this tick lacks, each with why: the reason of the source that provides it,
/// or that the source worked and gave no value.
fn unavailable(collected: &Collected) -> Vec<(Metric, String)> {
    let mut found: Vec<(Metric, String)> = Vec::new();
    for line in collected.report.lines() {
        if let Availability::Unavailable { reason } = &line.availability {
            for metric in &line.provides {
                if !found.iter().any(|(known, _)| known == metric) {
                    found.push((*metric, reason.clone()));
                }
            }
        }
    }
    // Another source may give a reading that this one cannot: then it is not missing.
    found.retain(|(metric, _)| {
        !collected
            .sample
            .readings
            .iter()
            .any(|reading| reading.metric == *metric)
    });
    for (_, metric, _) in COLUMNS {
        let present = value_of(&collected.sample.readings, metric).is_some();
        if !present && !found.iter().any(|(known, _)| *known == metric) {
            found.push((metric, "no reading in this tick".to_owned()));
        }
    }
    let frames = Metric::FrameRate;
    if value_of(&collected.sample.readings, frames).is_none()
        && !found.iter().any(|(known, _)| *known == frames)
    {
        let reason = if collected.game_in_front {
            "no reading in this tick"
        } else {
            "it is read while a game is in the foreground, and none is now"
        };
        found.push((frames, reason.to_owned()));
    }
    found
}

/// The header of the stream.
fn header() -> String {
    // As wide as the time of day, `14:05:09`.
    let mut line = String::from("Time    ");
    for (title, _, width) in COLUMNS {
        line.push_str("  ");
        line.push_str(&pad_left(title, width));
    }
    line
}

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Usage`] for a count of zero, [`CliError::Config`] when the configuration cannot be
/// used, and [`CliError::Closed`] when the reader of the output goes away, which ends the command
/// quietly.
pub fn run(ctx: &Context, args: &WatchArgs, out: &mut Output) -> Result<(), CliError> {
    if args.count == Some(0) {
        return Err(CliError::usage(
            "--count is zero",
            "give at least 1, or leave it out to watch until you press Ctrl+C",
        ));
    }
    let config = ctx.config()?;
    let seconds = args
        .interval
        .unwrap_or(config.sampling.interval_seconds)
        .max(1);
    let (style, clock) = (out.style(), out.clock());
    let mut collector = Collector::new(config.collector_config());
    // The first tick only measures: rates need two readings.
    let _ = collector.tick(OffsetDateTime::now_utc());
    thread::sleep(Duration::from_secs(u64::from(seconds)));

    let mut printed = 0_u32;
    loop {
        let at = OffsetDateTime::now_utc();
        let collected = collector.tick(at);
        let missing = unavailable(&collected);
        if out.json() {
            let data = json!({
                "interval_seconds": seconds,
                "readings": collected
                    .sample
                    .readings
                    .iter()
                    .map(|reading| json!({
                        "metric": reading.metric.name(),
                        "label": reading.label,
                        "unit": name_of(&reading.metric.unit()),
                        "value": reading.value,
                    }))
                    .collect::<Vec<_>>(),
                "unavailable": missing
                    .iter()
                    .map(|(metric, reason)| json!({ "metric": metric.name(), "reason": reason }))
                    .collect::<Vec<_>>(),
            });
            let page = out.page();
            out.result("watch", at, &data, &page, &[])?;
        } else {
            if printed == 0 {
                out.line(&header())?;
                out.flush()?;
                for (metric, reason) in &missing {
                    output::note(&format!("{} is unavailable: {reason}", metric.name()));
                }
            }
            let mut line = clock.time_of_day(at);
            for (_, metric, width) in COLUMNS {
                let cell = match value_of(&collected.sample.readings, metric) {
                    Some(value) => format::reading(&style, metric, value),
                    None => "-".to_owned(),
                };
                line.push_str("  ");
                line.push_str(&pad_left(&cell, width));
            }
            out.line(&line)?;
            out.flush()?;
        }
        printed += 1;
        if args.count.is_some_and(|count| printed >= count) {
            return Ok(());
        }
        thread::sleep(Duration::from_secs(u64::from(seconds)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::{SourceReport, Update};
    use crate::model::Sample;

    // Mistake caught: a person told that no game is in front while one is, which sends them looking
    // for a fault that is not there, or told nothing at all about a frame rate that is missing.
    #[test]
    fn a_missing_frame_rate_is_explained_by_whether_a_game_is_in_front() {
        let reason = |game_in_front: bool, readings: Vec<Reading>| {
            let collected = Collected {
                sample: Sample {
                    at: OffsetDateTime::UNIX_EPOCH,
                    readings,
                },
                usage: Vec::new(),
                sessions: Update::default(),
                report: SourceReport::default(),
                game_in_front,
            };
            unavailable(&collected)
                .into_iter()
                .find(|(metric, _)| *metric == Metric::FrameRate)
                .map(|(_, reason)| reason)
        };

        let away = reason(false, Vec::new()).expect("a reason");
        assert!(away.contains("none is now"), "{away}");
        let started = reason(true, Vec::new()).expect("a reason");
        assert!(!started.contains("none is now"), "{started}");
        let read = Reading::new(Metric::FrameRate, None, 60.0);
        assert_eq!(reason(true, read.into_iter().collect()), None);
    }
}
