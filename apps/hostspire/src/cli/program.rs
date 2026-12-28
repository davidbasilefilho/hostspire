//! The history of one program across all its sessions: how long it ran, how often, and how its
//! readings moved from one session to the next.
//!
//! A reading that a session did not measure is left out of that session's figures: it is never
//! counted as zero, and the number of sessions that measured it is always shown.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::history::{NOTHING_RECORDED, Timed};
use crate::cli::output::format::{self, Clock, name_of, series_name};
use crate::cli::output::{Cell, Column, Page, Style, Table, Tone};
use crate::model::{ActivityKind, Metric, SeriesStats, SessionOutcome, Stats};

/// A program as its sessions name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    /// The stable identity that every session of the program shares.
    pub key: String,
    /// The name of the most recent session.
    pub name: String,
    /// What the program is.
    pub kind: ActivityKind,
}

impl Program {
    /// The program as JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({ "key": self.key, "name": self.name, "kind": name_of(&self.kind) })
    }
}

/// The programs of `sessions`, oldest sessions first so that the newest name wins.
#[must_use]
pub fn programs(sessions: &[Timed]) -> Vec<Program> {
    let mut found: BTreeMap<String, Program> = BTreeMap::new();
    for row in sessions {
        let key = row.record.detail.program.clone();
        found.insert(
            key.clone(),
            Program {
                key,
                name: row.record.session.activity.name.clone(),
                kind: row.record.session.activity.kind,
            },
        );
    }
    found.into_values().collect()
}

/// The programs that `wanted` names, from the most exact kind of match that finds any: its key,
/// its name in any case, or a part of its name.
fn candidates<'a>(known: &'a [Program], wanted: &str) -> Vec<&'a Program> {
    let lower = wanted.to_lowercase();
    let by_key = known.iter().filter(|p| p.key == wanted);
    let by_name = known.iter().filter(|p| p.name.to_lowercase() == lower);
    let by_part = known
        .iter()
        .filter(|p| p.name.to_lowercase().contains(&lower));
    [
        by_key.collect::<Vec<_>>(),
        by_name.collect(),
        by_part.collect(),
    ]
    .into_iter()
    .find(|matches| !matches.is_empty())
    .unwrap_or_default()
}

/// As [`resolve`], except that a name that fits several programs is asked about where a question
/// may be asked: the person picks one of them.
///
/// # Errors
///
/// As [`resolve`], and [`CliError::Cancelled`] when the person cancels the question.
pub fn resolve_or_ask(ctx: &Context, known: &[Program], wanted: &str) -> Result<Program, CliError> {
    let wanted = wanted.trim();
    let fitting = candidates(known, wanted);
    if fitting.len() > 1
        && let Some(mut prompter) = ctx.prompter()
    {
        let options: Vec<String> = fitting
            .iter()
            .map(|p| format!("{} ({}, key {})", p.name, name_of(&p.kind), p.key))
            .collect();
        let at = prompter.select(
            &format!("`{wanted}` fits {} programs. Which one?", fitting.len()),
            "",
            &options,
            0,
        )?;
        return Ok(fitting[at].clone());
    }
    resolve(known, wanted)
}

/// The program that `wanted` names: its key, its name in any case, or a part of its name that only
/// one program has.
///
/// # Errors
///
/// [`CliError::Missing`] when no program matches and [`CliError::Usage`] when several do.
pub fn resolve(known: &[Program], wanted: &str) -> Result<Program, CliError> {
    let wanted = wanted.trim();
    match candidates(known, wanted).as_slice() {
        [] => {}
        [one] => return Ok((*one).clone()),
        many => {
            let keys: Vec<&str> = many.iter().map(|p| p.key.as_str()).collect();
            return Err(CliError::usage(
                format!("`{wanted}` names {} programs", many.len()),
                format!("use one of their keys: {}", keys.join(", ")),
            ));
        }
    }
    if known.is_empty() {
        return Err(CliError::missing(
            format!("no program called `{wanted}` has a session in this period"),
            NOTHING_RECORDED,
        ));
    }
    let names: Vec<&str> = known.iter().take(8).map(|p| p.name.as_str()).collect();
    Err(CliError::missing(
        format!("no program called `{wanted}` has a session in this period"),
        format!(
            "programs with sessions include {}; `hostspire sessions --since 90d` lists them",
            names.join(", ")
        ),
    ))
}

/// How a figure moved, in its own unit and as a share of where it started.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Change {
    /// After minus before.
    pub delta: f64,
    /// The same as a percentage of before; absent when before is zero.
    pub percent: Option<f64>,
}

impl Change {
    /// The change from `before` to `after`.
    #[must_use]
    pub fn between(before: f64, after: f64) -> Change {
        let delta = after - before;
        Change {
            delta,
            percent: (before != 0.0).then(|| delta / before.abs() * 100.0),
        }
    }

    /// The change between the means of two sets of readings, when both have readings.
    #[must_use]
    pub fn of_means(before: Option<Stats>, after: Option<Stats>) -> Option<Change> {
        let (before, after) = (mean(before?)?, mean(after?)?);
        Some(Change::between(before, after))
    }

    /// The change as JSON fields: `change` and `change_percent`, null when it cannot be told.
    #[must_use]
    pub fn json(change: Option<Change>) -> (Value, Value) {
        (
            change.map_or(Value::Null, |c| json!(c.delta)),
            change
                .and_then(|c| c.percent)
                .map_or(Value::Null, |p| json!(p)),
        )
    }
}

/// The mean of readings, or `None` when there are none.
#[must_use]
pub fn mean(stats: Stats) -> Option<f64> {
    (stats.count > 0)
        .then(|| stats.mean())
        .filter(|m| m.is_finite())
}

/// The series of `metric` in a session's statistics: the unlabelled one when there is one.
#[must_use]
pub fn pick(stats: &[SeriesStats], metric: Metric) -> Option<&SeriesStats> {
    stats
        .iter()
        .find(|series| series.metric == metric && series.label.is_none())
        .or_else(|| stats.iter().find(|series| series.metric == metric))
}

/// One reading followed from session to session.
#[derive(Debug, Clone, PartialEq)]
pub struct Trend {
    /// What is measured.
    pub metric: Metric,
    /// Which instance of the metric.
    pub label: Option<String>,
    /// How many sessions measured it.
    pub measured: usize,
    /// The mean in the first session that measured it.
    pub first: f64,
    /// The mean in the latest session that measured it.
    pub latest: f64,
    /// How the mean moved from the first to the latest; absent with one session.
    pub change: Option<Change>,
    /// The lowest mean of any session.
    pub lowest: f64,
    /// The highest mean of any session.
    pub highest: f64,
}

/// What one program's sessions add up to.
#[derive(Debug, Clone, PartialEq)]
pub struct Overview {
    /// The program.
    pub program: Program,
    /// How many sessions.
    pub sessions: usize,
    /// Their total time, in seconds.
    pub seconds: f64,
    /// Time in the foreground, in seconds.
    pub foreground_seconds: f64,
    /// When the first session started.
    pub first_started: OffsetDateTime,
    /// When the latest session started.
    pub last_started: OffsetDateTime,
    /// Sessions by how they ended: ended, crashed, interrupted, open.
    pub outcomes: [usize; 4],
    /// The versions of the program seen, oldest first.
    pub versions: Vec<String>,
    /// The graphics drivers seen, oldest first.
    pub drivers: Vec<String>,
    /// How each reading moved between sessions.
    pub trends: Vec<Trend>,
}

/// The distinct values of one detail of the sessions, in the order they first appear.
fn seen<'a>(rows: &[&'a Timed], detail: impl Fn(&'a Timed) -> Option<&'a String>) -> Vec<String> {
    let mut found = Vec::new();
    for row in rows {
        if let Some(value) = detail(row)
            && !found.contains(value)
        {
            found.push(value.clone());
        }
    }
    found
}

impl Overview {
    /// The overview of `rows`, the sessions of `program` oldest first; `None` when there are none.
    #[must_use]
    pub fn of(program: Program, rows: &[&Timed]) -> Option<Overview> {
        let (first, last) = (rows.first()?, rows.last()?);
        let mut outcomes = [0; 4];
        let mut points: BTreeMap<(Metric, Option<String>), Vec<f64>> = BTreeMap::new();
        for row in rows {
            let slot = match row.record.session.outcome {
                SessionOutcome::Ended => 0,
                SessionOutcome::Crashed => 1,
                SessionOutcome::Interrupted => 2,
                SessionOutcome::Open => 3,
            };
            outcomes[slot] += 1;
            for series in &row.record.session.stats {
                if let Some(value) = mean(series.judged().stats) {
                    points
                        .entry((series.metric, series.label.clone()))
                        .or_default()
                        .push(value);
                }
            }
        }
        let trends = points
            .into_iter()
            .filter_map(|((metric, label), means)| {
                let (first, latest) = (*means.first()?, *means.last()?);
                Some(Trend {
                    metric,
                    label,
                    measured: means.len(),
                    first,
                    latest,
                    change: (means.len() > 1).then(|| Change::between(first, latest)),
                    lowest: means.iter().copied().fold(f64::INFINITY, f64::min),
                    highest: means.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                })
            })
            .collect();
        Some(Overview {
            program,
            sessions: rows.len(),
            seconds: rows.iter().map(|row| row.seconds).sum(),
            foreground_seconds: rows
                .iter()
                .map(|row| row.record.detail.foreground_seconds as f64)
                .sum(),
            first_started: first.record.session.started_at,
            last_started: last.record.session.started_at,
            outcomes,
            versions: seen(rows, |row| row.record.detail.program_version.as_ref()),
            drivers: seen(rows, |row| row.record.detail.driver_version.as_ref()),
            trends,
        })
    }

    /// The overview as JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let trends: Vec<Value> = self
            .trends
            .iter()
            .map(|trend| {
                let (change, percent) = Change::json(trend.change);
                json!({
                    "metric": trend.metric.name(),
                    "label": trend.label,
                    "unit": name_of(&trend.metric.unit()),
                    "sessions_measured": trend.measured,
                    "first_mean": trend.first,
                    "latest_mean": trend.latest,
                    "change": change,
                    "change_percent": percent,
                    "lowest_mean": trend.lowest,
                    "highest_mean": trend.highest,
                })
            })
            .collect();
        json!({
            "program": self.program.to_json(),
            "sessions": self.sessions,
            "seconds": self.seconds,
            "foreground_seconds": self.foreground_seconds,
            "first_started_at": format::utc(self.first_started),
            "last_started_at": format::utc(self.last_started),
            "outcomes": {
                "ended": self.outcomes[0],
                "crashed": self.outcomes[1],
                "interrupted": self.outcomes[2],
                "open": self.outcomes[3],
            },
            "program_versions": self.versions,
            "driver_versions": self.drivers,
            "trends": trends,
        })
    }

    /// Writes the overview onto `page`: the totals, then how each reading moved.
    pub fn render(&self, page: &mut Page, style: &Style, clock: Clock) {
        page.title(&format!(
            "{} ({})",
            self.program.name,
            name_of(&self.program.kind)
        ));
        let [ended, crashed, interrupted, open] = self.outcomes;
        let tally = |sessions: usize, tone: Tone| {
            Cell::tone(
                sessions.to_string(),
                if sessions > 0 { tone } else { Tone::Quiet },
            )
        };
        page.fields(&[
            ("Sessions", Cell::plain(self.sessions.to_string())),
            ("Total time", Cell::plain(format::duration(self.seconds))),
            (
                "In the foreground",
                Cell::plain(format::duration(self.foreground_seconds)),
            ),
            (
                "First session",
                Cell::plain(clock.minutes(self.first_started)),
            ),
            (
                "Latest session",
                Cell::plain(clock.minutes(self.last_started)),
            ),
            ("Ended normally", tally(ended, Tone::Good)),
            ("Crashed", tally(crashed, Tone::Bad)),
            ("Cut short by a shutdown", tally(interrupted, Tone::Warn)),
            ("Still running", tally(open, Tone::Good)),
            ("Program versions", Cell::plain(listed(&self.versions))),
            ("Driver versions", Cell::plain(listed(&self.drivers))),
        ]);
        if self.trends.is_empty() {
            page.blank();
            page.text("No session has readings, so there is nothing to compare between sessions.");
            return;
        }
        page.title(if self.program.kind == ActivityKind::Game {
            "How the readings moved between sessions (mean of each session while in front)"
        } else {
            "How the readings moved between sessions (mean of each session)"
        });
        let mut table = Table::new(vec![
            Column::left("Reading").flexible(),
            Column::right("Sessions"),
            Column::right("First"),
            Column::right("Latest"),
            Column::right("Change"),
            Column::right("%"),
            Column::right("Lowest"),
            Column::right("Highest"),
        ]);
        for trend in &self.trends {
            let metric = trend.metric;
            let value = |v: f64| Cell::plain(format::reading(style, metric, v));
            let (change, percent) = match trend.change {
                Some(change) => (
                    Cell::plain(format::change(style, metric, change.delta)),
                    Cell::plain(
                        change
                            .percent
                            .map_or_else(|| "-".to_owned(), format::percent),
                    ),
                ),
                None => (Cell::tone("one session", Tone::Quiet), Cell::plain("-")),
            };
            table.push(vec![
                Cell::plain(series_name(metric, trend.label.as_deref())),
                Cell::plain(format!("{} of {}", trend.measured, self.sessions)),
                value(trend.first),
                value(trend.latest),
                change,
                percent,
                value(trend.lowest),
                value(trend.highest),
            ]);
        }
        page.table(&table);
        page.blank();
        page.text(
            "Readings that no session measured are not listed: this machine could not read them, and `hostspire doctor` says why.",
        );
    }
}

/// A list of values for a line, or a word that says there are none.
fn listed(values: &[String]) -> String {
    if values.is_empty() {
        "unknown".to_owned()
    } else {
        values.join(", ")
    }
}

/// What a person has to know to read a frame rate, when any of the sessions has one: a game that
/// generates frames shows more of them than it draws, and the two cannot be told apart.
#[must_use]
pub fn frame_rate_note(rows: &[&Timed]) -> Option<String> {
    measured_metrics(rows)
        .contains(&Metric::FrameRate)
        .then(|| {
            format!(
                "{} counts the frames that reached the display, also those that the game or the graphics driver generated between two that were drawn.",
                Metric::FrameRate.name()
            )
        })
}

/// The metrics that appear in any of the sessions, sorted, for the column of a session table.
#[must_use]
pub fn measured_metrics(rows: &[&Timed]) -> BTreeSet<Metric> {
    rows.iter()
        .flat_map(|row| row.record.session.stats.iter().map(|series| series.metric))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(key: &str, name: &str) -> Program {
        Program {
            key: key.to_owned(),
            name: name.to_owned(),
            kind: ActivityKind::Game,
        }
    }

    // Mistake caught: a part of a name beating an exact one, so that a person who types the full
    // name of a game is asked to pick between it and a longer title that contains it.
    #[test]
    fn the_most_exact_kind_of_match_wins_and_only_ties_are_several() {
        let known = [
            program("orbit", "Orbit"),
            program("orbit-2", "Orbit Racer 2"),
            program("orbit-x", "Orbit Racer X"),
        ];

        assert_eq!(candidates(&known, "orbit").len(), 1, "the key");
        assert_eq!(candidates(&known, "ORBIT").len(), 1, "the name in any case");
        assert_eq!(candidates(&known, "racer").len(), 2, "a part that fits two");
        assert!(candidates(&known, "chess").is_empty());
    }
}
