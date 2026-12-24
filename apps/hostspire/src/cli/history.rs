//! Where the history comes from: the database of this machine, or the files that `sync pull`
//! fetched from another machine. Sessions, events and period summaries look the same from both,
//! so the commands that read them have one code path.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::ControlFlow;

use crate::cli::context::{Context, Heartbeat};
use crate::cli::error::CliError;
use crate::cli::output::format::{ago, name_of};
use crate::cli::pick;
use crate::model::{Event, Metric, OffsetDateTime, SeriesStats, SessionOutcome, Stats, Uuid};
use crate::store::{
    EventTotals, Period, PeriodSummary, SessionDetail, SessionExtras, SessionRecord, SessionTotals,
    Store,
};
use crate::sync::{Config as SyncConfig, Document, HourFile, Identity, Synchroniser};

/// What a command says when the database does not exist: the next step to take.
pub const NOTHING_RECORDED: &str = "Nothing has been recorded yet. Run `hostspire setup` to record at every login, or `hostspire run` to record in this terminal.";

/// A session with its length, which a session that is still open takes from the last heartbeat.
#[derive(Debug, Clone)]
pub struct Timed {
    /// The session and what is known about it.
    pub record: SessionRecord,
    /// How long it lasted, in seconds.
    pub seconds: f64,
}

/// The history that a command reads.
pub enum Source {
    /// Nothing has been recorded on this machine: there is no database yet.
    Nothing,
    /// The database of this machine.
    Local(Store),
    /// The files of another machine, read from the objects of the synchronisation repository.
    Machine {
        /// The machine.
        id: Uuid,
        /// The repository it was pulled into.
        synchroniser: Synchroniser,
        /// How many of its files could not be read.
        unread: Cell<usize>,
    },
}

/// Opens the history of the machine whose id is `requested`, or of this one when there is none.
/// `--machine` without an id, which is `Some(None)`, asks which machine on a terminal.
///
/// # Errors
///
/// [`CliError::Usage`] when `requested` is not an id or is missing where nothing may be asked,
/// [`CliError::Missing`] when synchronisation is not set up, [`CliError::Cancelled`] when the person
/// cancels the question, and the errors of opening the database or the repository.
pub fn open(ctx: &Context, requested: &Option<Option<String>>) -> Result<Source, CliError> {
    let own = |ctx: &Context| -> Result<Source, CliError> {
        Ok(match ctx.read_store()? {
            Some(store) => Source::Local(store),
            None => Source::Nothing,
        })
    };
    let id = match requested {
        None => return own(ctx),
        Some(Some(text)) => Uuid::parse_str(text.trim()).map_err(|_| {
            CliError::usage(
                format!("`{text}` is not a machine id"),
                "use an id that `hostspire sync machines` lists",
            )
        })?,
        Some(None) => pick::machine(ctx, "--machine")?,
    };
    if Identity::peek(ctx.paths.data_dir()) == Some(id) {
        return own(ctx);
    }
    let config = ctx.config()?;
    if config.sync.remote.is_empty() {
        return Err(CliError::missing(
            "synchronisation is not set up, so there are no other machines to read",
            "run `hostspire sync setup <address>` or `hostspire sync setup --create <name>`",
        ));
    }
    let synchroniser =
        Synchroniser::open(SyncConfig::new(ctx.paths.sync_dir(), &config.sync.remote))?;
    Ok(Source::Machine {
        id,
        synchroniser,
        unread: Cell::new(0),
    })
}

/// A session with its length. An open session lasts until `alive`, the last heartbeat.
fn timed(record: SessionRecord, alive: Option<OffsetDateTime>) -> Timed {
    let started = record.session.started_at;
    let end = record.session.ended_at.or(alive).unwrap_or(started);
    let seconds = (end - started).as_seconds_f64().max(0.0);
    Timed { record, seconds }
}

/// Whether a session of another machine ran at any time of `period`. One without an end was still open
/// when it was published.
fn ran_during(period: Period, started: OffsetDateTime, ended: Option<OffsetDateTime>) -> bool {
    started < period.end && (started >= period.start || ended.is_none_or(|end| end > period.start))
}

/// Reads the hour files of a pulled machine, oldest first, and counts those that were left out.
fn read_hours(
    machine: Uuid,
    synchroniser: &Synchroniser,
    unread: &Cell<usize>,
    mut visit: impl FnMut(&HourFile),
) -> Result<(), CliError> {
    let report = synchroniser.documents(machine, |document| {
        if let Document::Hour(file) = &document {
            visit(file);
        }
        ControlFlow::Continue(())
    })?;
    unread.set(report.skipped.len());
    Ok(())
}

/// What a period holds, as it is gathered from the hour files of another machine.
struct Accum {
    period: Period,
    minutes: BTreeSet<i64>,
    series: BTreeMap<(Metric, Option<String>), Stats>,
    sessions: BTreeMap<String, SessionTotals>,
    events: BTreeMap<String, EventTotals>,
    sessions_seen: HashSet<Uuid>,
    events_seen: HashSet<String>,
}

impl Accum {
    fn new(period: Period) -> Accum {
        Accum {
            period,
            minutes: BTreeSet::new(),
            series: BTreeMap::new(),
            sessions: BTreeMap::new(),
            events: BTreeMap::new(),
            sessions_seen: HashSet::new(),
            events_seen: HashSet::new(),
        }
    }

    fn holds(&self, at: OffsetDateTime) -> bool {
        at >= self.period.start && at < self.period.end
    }

    /// Adds what one hour file holds that belongs to the period.
    fn add(&mut self, file: &HourFile) {
        for minute in &file.document.minutes {
            if !self.holds(minute.minute) {
                continue;
            }
            self.minutes.insert(minute.minute.unix_timestamp());
            for series in &minute.series {
                self.series
                    .entry((series.metric, series.label.clone()))
                    .and_modify(|stats| stats.merge(&series.stats))
                    .or_insert(series.stats);
            }
        }
        for session in &file.document.sessions {
            if !self.holds(session.started_at) || !self.sessions_seen.insert(session.id) {
                continue;
            }
            let totals = self
                .sessions
                .entry(name_of(&session.activity.kind))
                .or_insert(SessionTotals {
                    kind: session.activity.kind,
                    sessions: 0,
                    seconds: 0.0,
                    crashed: 0,
                    interrupted: 0,
                });
            totals.sessions += 1;
            if let Some(end) = session.ended_at {
                totals.seconds += (end - session.started_at).as_seconds_f64().max(0.0);
            }
            match session.outcome {
                SessionOutcome::Crashed => totals.crashed += 1,
                SessionOutcome::Interrupted => totals.interrupted += 1,
                SessionOutcome::Open | SessionOutcome::Ended => {}
            }
        }
        for event in &file.document.events {
            if !self.holds(event.at) || !self.events_seen.insert(event.key.clone()) {
                continue;
            }
            self.events
                .entry(name_of(&event.kind))
                .and_modify(|totals| {
                    totals.count += 1;
                    totals.worst = totals.worst.max(event.severity);
                })
                .or_insert(EventTotals {
                    kind: event.kind,
                    count: 1,
                    worst: event.severity,
                });
        }
    }

    fn summary(self) -> PeriodSummary {
        PeriodSummary {
            period: self.period,
            minutes: self.minutes.len() as u64,
            series: self
                .series
                .into_iter()
                .map(|((metric, label), stats)| SeriesStats {
                    metric,
                    label,
                    stats,
                    p05: None,
                    p95: None,
                    foreground: None,
                })
                .collect(),
            sessions: self.sessions.into_values().collect(),
            events: self.events.into_values().collect(),
        }
    }
}

impl Source {
    /// The sessions that ran at any time of the period, oldest first, without their series. One that
    /// began before the period and went on in it is among them.
    ///
    /// # Errors
    ///
    /// The errors of reading the database or the files of the machine.
    pub fn sessions(&self, period: Period) -> Result<Vec<Timed>, CliError> {
        match self {
            Source::Nothing => Ok(Vec::new()),
            Source::Local(store) => {
                let alive = store.heartbeat_at()?;
                Ok(store
                    .sessions_during(period)?
                    .into_iter()
                    .map(|record| timed(record, alive))
                    .collect())
            }
            Source::Machine {
                id,
                synchroniser,
                unread,
            } => {
                let mut found: Vec<Timed> = Vec::new();
                let mut seen: HashSet<Uuid> = HashSet::new();
                read_hours(*id, synchroniser, unread, |file| {
                    let mut details: HashMap<Uuid, SessionDetail> = file
                        .session_details
                        .iter()
                        .filter_map(|value| {
                            serde_json::from_value::<SessionExtras>(value.clone()).ok()
                        })
                        .map(|extras| (extras.id, extras.detail))
                        .collect();
                    for session in &file.document.sessions {
                        let started = session.started_at;
                        if !ran_during(period, started, session.ended_at)
                            || !seen.insert(session.id)
                        {
                            continue;
                        }
                        let mut detail = details.remove(&session.id).unwrap_or_else(|| {
                            SessionDetail::new(session.activity.executable.clone())
                        });
                        detail.series = None;
                        let seconds = session
                            .ended_at
                            .map_or(0.0, |end| (end - started).as_seconds_f64().max(0.0));
                        found.push(Timed {
                            record: SessionRecord {
                                session: session.clone(),
                                detail,
                            },
                            seconds,
                        });
                    }
                })?;
                found.sort_by_key(|row| row.record.session.started_at);
                Ok(found)
            }
        }
    }

    /// The events of the period, oldest first.
    ///
    /// # Errors
    ///
    /// The errors of reading the database or the files of the machine.
    pub fn events(&self, period: Period) -> Result<Vec<Event>, CliError> {
        match self {
            Source::Nothing => Ok(Vec::new()),
            Source::Local(store) => Ok(store.events(period)?),
            Source::Machine {
                id,
                synchroniser,
                unread,
            } => {
                let mut found: Vec<Event> = Vec::new();
                let mut seen: HashSet<String> = HashSet::new();
                read_hours(*id, synchroniser, unread, |file| {
                    for event in &file.document.events {
                        if event.at >= period.start
                            && event.at < period.end
                            && seen.insert(event.key.clone())
                        {
                            found.push(event.clone());
                        }
                    }
                })?;
                found.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.key.cmp(&b.key)));
                Ok(found)
            }
        }
    }

    /// What each of the periods holds: the readings merged from the minute rollups, the sessions
    /// and the events.
    ///
    /// # Errors
    ///
    /// The errors of reading the database or the files of the machine.
    pub fn summaries(&self, periods: &[Period]) -> Result<Vec<PeriodSummary>, CliError> {
        match self {
            Source::Nothing => Ok(periods
                .iter()
                .map(|period| Accum::new(*period).summary())
                .collect()),
            Source::Local(store) => periods
                .iter()
                .map(|period| store.summary(*period).map_err(CliError::from))
                .collect(),
            Source::Machine {
                id,
                synchroniser,
                unread,
            } => {
                let mut accums: Vec<Accum> = periods.iter().map(|p| Accum::new(*p)).collect();
                read_hours(*id, synchroniser, unread, |file| {
                    for accum in &mut accums {
                        accum.add(file);
                    }
                })?;
                Ok(accums.into_iter().map(Accum::summary).collect())
            }
        }
    }

    /// What two periods hold, for a comparison.
    ///
    /// # Errors
    ///
    /// The errors of reading the database or the files of the machine.
    pub fn pair(
        &self,
        first: Period,
        second: Period,
    ) -> Result<(PeriodSummary, PeriodSummary), CliError> {
        let mut both = self.summaries(&[first, second])?.into_iter();
        match (both.next(), both.next()) {
            (Some(first), Some(second)) => Ok((first, second)),
            _ => Err(CliError::missing(
                "the two periods could not be summarised",
                "run the command again",
            )),
        }
    }

    /// What the person should know about the data besides the result: that nothing was recorded,
    /// that the service is not running so the newest data is missing, or that files were left out.
    #[must_use]
    pub fn notes(&self, now: OffsetDateTime) -> Vec<String> {
        match self {
            Source::Nothing => vec![NOTHING_RECORDED.to_owned()],
            Source::Local(store) => match Heartbeat::read(store) {
                Ok(heartbeat) if !heartbeat.alive(now) => vec![match heartbeat.age(now) {
                    Some(age) => format!(
                        "The service is not running (last seen {}), so the newest data is missing. Start it with `hostspire service start`, or record in this terminal with `hostspire run`.",
                        ago(age)
                    ),
                    None => NOTHING_RECORDED.to_owned(),
                }],
                _ => Vec::new(),
            },
            Source::Machine { unread, .. } if unread.get() > 0 => vec![format!(
                "{} files of that machine could not be read, so its history is incomplete: they are damaged or were written by a newer hostspire.",
                unread.get()
            )],
            Source::Machine { .. } => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use time::Duration;

    use super::*;

    // Mistake caught: the sessions of another machine chosen by when they began, so that its list
    // leaves out a game that was already running, or one that was still open when it was published.
    #[test]
    fn a_session_of_another_machine_counts_for_every_period_it_ran_in() {
        let hour = |hours: i64| OffsetDateTime::UNIX_EPOCH + Duration::hours(hours);
        let period = Period::new(hour(10), hour(12)).expect("a period");

        assert!(ran_during(period, hour(8), Some(hour(11))));
        assert!(ran_during(period, hour(8), None), "still open");
        assert!(ran_during(period, hour(11), Some(hour(13))));
        assert!(!ran_during(period, hour(8), Some(hour(10))), "over before");
        assert!(!ran_during(period, hour(12), None), "began after");
    }
}
