//! Sessions and the history of one program: its time, its sessions, the trend of a metric across them
//! and the comparison of two periods, versions or drivers.
//!
//! A session belongs to the period it started in, so a session that crosses midnight, or the end of any
//! period, is counted once and its whole time and statistics stay together.

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, Row, Rows, TransactionBehavior};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::instant::{from_ms, to_ms};
use super::query::{Period, mean_change};
use super::records::{known_text, stats_from_text, to_text, warn_skipped};
use super::series::SessionSeries;
use super::{
    Activity, ActivityKind, Metric, OffsetDateTime, SeriesStats, Session, SessionOutcome, Stats,
    Store, StoreError,
};

/// What the history of a program needs to know about a session beyond the model's [`Session`].
///
/// The model has no home for these yet, so they travel next to the session: in the database, in
/// [`SessionExtras`] when exported, and in the hour file in a `session_details` block of its own, with
/// one entry for each session, which names the session by its id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionDetail {
    /// Stable identity of the program, the same across sessions, updates and restarts, so that its
    /// history adds up. It is chosen by whoever classifies activities, such as `game:100`.
    pub program: String,
    /// Seconds of the session during which the program was in the foreground.
    pub foreground_seconds: u64,
    /// Version of the program, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_version: Option<String>,
    /// Version of the graphics driver in force during the session, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_version: Option<String>,
    /// Version of the operating system in force during the session, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_version: Option<String>,
    /// The 10 second series of the main metrics. Absent when not provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<SessionSeries>,
}

impl SessionDetail {
    /// A detail with a program and nothing else known.
    pub fn new(program: impl Into<String>) -> SessionDetail {
        SessionDetail {
            program: program.into(),
            foreground_seconds: 0,
            program_version: None,
            driver_version: None,
            system_version: None,
            series: None,
        }
    }
}

/// A session with its detail.
///
/// In JSON the fields of both sit side by side in one object, as the hour file has them in its
/// `sessions` and `session_details`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionRecord {
    /// The session as the model describes it.
    #[serde(flatten)]
    pub session: Session,
    /// The rest of what is known about it.
    #[serde(flatten)]
    pub detail: SessionDetail,
}

/// The detail of the session with this id, as exported.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionExtras {
    /// The session it belongs to, as in the hour document.
    pub id: Uuid,
    /// The detail, flattened into the session object of the hour file.
    #[serde(flatten)]
    pub detail: SessionDetail,
}

/// The time spent in one program.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProgramTotals {
    /// Stable identity of the program.
    pub program: String,
    /// Display name, from the most recent session.
    pub name: String,
    /// Category, from the most recent session.
    pub kind: ActivityKind,
    /// How many sessions started.
    pub sessions: u64,
    /// Total time of the sessions, in seconds. A running session counts up to the last sign of life of the service.
    pub seconds: f64,
    /// Time spent in the foreground, in seconds.
    pub foreground_seconds: f64,
    /// When the first session started.
    #[serde(with = "time::serde::rfc3339")]
    pub first_started_at: OffsetDateTime,
    /// When the most recent session started.
    #[serde(with = "time::serde::rfc3339")]
    pub last_started_at: OffsetDateTime,
}

/// One session's statistics for a metric, a point of a trend.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionPoint {
    /// The session.
    pub session: Uuid,
    /// When it started.
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    /// Its total time, in seconds.
    pub seconds: f64,
    /// Its foreground time, in seconds.
    pub foreground_seconds: u64,
    /// Program version in force, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program_version: Option<String>,
    /// Driver version in force, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver_version: Option<String>,
    /// System version in force, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_version: Option<String>,
    /// The metric over the session.
    pub stats: Stats,
    /// Its 5th percentile, where the session kept it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p05: Option<f64>,
    /// Its 95th percentile, where the session kept it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p95: Option<f64>,
}

/// Which sessions of a program take part in a comparison. Every criterion that is set must match.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Selection {
    /// Sessions that started in this period.
    pub period: Option<Period>,
    /// Sessions of this version of the program.
    pub program_version: Option<String>,
    /// Sessions under this graphics driver.
    pub driver_version: Option<String>,
    /// Sessions under this version of the operating system.
    pub system_version: Option<String>,
}

/// What a selection of sessions amounts to for one metric.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GroupStats {
    /// How many sessions were selected.
    pub sessions: u64,
    /// Their total time, in seconds.
    pub seconds: f64,
    /// Their foreground time, in seconds.
    pub foreground_seconds: f64,
    /// The metric over all of them together, absent when no selected session has it. Every reading
    /// counts once, so a long session weighs more than a short one in proportion to its time, which
    /// the mean of the sessions' means would get wrong.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<Stats>,
}

/// Two selections of one program's sessions side by side, for one metric.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionComparison {
    /// The first selection, usually the earlier or the baseline.
    pub first: GroupStats,
    /// The second selection.
    pub second: GroupStats,
    /// Mean of the second minus mean of the first; absent unless both have the metric.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean_change: Option<f64>,
    /// The same change as a percentage of the first mean; absent unless both have the metric and the first mean is not zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean_change_percent: Option<f64>,
}

const SESSION_COLUMNS: &str = "id, program, kind, name, executable, project, started_at, ended_at, outcome, \
     foreground_seconds, program_version, driver_version, system_version, stats";

/// The session of a row, or `None` when its activity kind or outcome is a name a newer version
/// added, so the caller skips and counts it instead of failing the whole read. A metric of its
/// statistics that this version does not know is left out and counted in `skipped`.
pub(super) fn record_from_row(
    row: &Row<'_>,
    skipped: &mut usize,
) -> Result<Option<SessionRecord>, StoreError> {
    let kind: String = row.get("kind")?;
    let outcome: String = row.get("outcome")?;
    let (Some(kind), Some(outcome)) = (
        known_text::<ActivityKind>(&kind),
        known_text::<SessionOutcome>(&outcome),
    ) else {
        return Ok(None);
    };
    let id: String = row.get("id")?;
    let ended_at: Option<i64> = row.get("ended_at")?;
    let stats: String = row.get("stats")?;
    let foreground: i64 = row.get("foreground_seconds")?;
    Ok(Some(SessionRecord {
        session: Session {
            id: Uuid::parse_str(&id).map_err(|error| StoreError::Corrupt(error.to_string()))?,
            activity: Activity {
                kind,
                name: row.get("name")?,
                executable: row.get("executable")?,
                project: row.get("project")?,
            },
            started_at: from_ms(row.get("started_at")?)?,
            ended_at: ended_at.map(from_ms).transpose()?,
            outcome,
            stats: stats_from_text(&stats, skipped)?,
        },
        detail: SessionDetail {
            program: row.get("program")?,
            foreground_seconds: u64::try_from(foreground)
                .map_err(|_| StoreError::Corrupt("foreground time".to_owned()))?,
            program_version: row.get("program_version")?,
            driver_version: row.get("driver_version")?,
            system_version: row.get("system_version")?,
            series: None,
        },
    }))
}

/// The bounds of an optional period in milliseconds, which a query reads as no bound when absent.
fn bounds(period: Option<Period>) -> Result<(Option<i64>, Option<i64>), StoreError> {
    match period {
        None => Ok((None, None)),
        Some(period) => {
            Period::new(period.start, period.end)?;
            Ok((Some(to_ms(period.start)?), Some(to_ms(period.end)?)))
        }
    }
}

fn seconds(started_at: i64, ended_at: Option<i64>, last_alive: Option<i64>) -> f64 {
    // A running session lasts until the service last reported being alive.
    let end = ended_at.or(last_alive).unwrap_or(started_at);
    (end - started_at).max(0) as f64 / 1000.0
}

impl Store {
    /// Stores a session, or replaces the one with the same id. A running session is stored again as it
    /// progresses and when it ends.
    ///
    /// The series is replaced when the record has one and left as it was when it has none, so a cheap
    /// progress update does not have to resend it. A session that was already exported to the data
    /// repository stays exported; later changes remain local.
    ///
    /// # Errors
    ///
    /// Fails when a time is out of range, the series cannot be stored, or SQLite fails; nothing is stored then.
    pub fn record_session(&mut self, record: &SessionRecord) -> Result<(), StoreError> {
        let (session, detail) = (&record.session, &record.detail);
        let id = session.id.to_string();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO session (id, program, kind, name, executable, project, started_at, ended_at, outcome,
                                  foreground_seconds, program_version, driver_version, system_version, stats)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT (id) DO UPDATE SET
                 program = excluded.program, kind = excluded.kind, name = excluded.name,
                 executable = excluded.executable, project = excluded.project,
                 started_at = excluded.started_at, ended_at = excluded.ended_at, outcome = excluded.outcome,
                 foreground_seconds = excluded.foreground_seconds, program_version = excluded.program_version,
                 driver_version = excluded.driver_version, system_version = excluded.system_version,
                 stats = excluded.stats",
            (
                &id,
                &detail.program,
                to_text(&session.activity.kind)?,
                &session.activity.name,
                &session.activity.executable,
                &session.activity.project,
                to_ms(session.started_at)?,
                session.ended_at.map(to_ms).transpose()?,
                to_text(&session.outcome)?,
                i64::try_from(detail.foreground_seconds).map_err(|_| StoreError::TimeOutOfRange)?,
                &detail.program_version,
                &detail.driver_version,
                &detail.system_version,
                serde_json::to_string(&session.stats)?,
            ),
        )?;
        if let Some(series) = &detail.series {
            tx.execute(
                "INSERT INTO session_series (session, data) VALUES (?1, ?2)
                 ON CONFLICT (session) DO UPDATE SET data = excluded.data",
                (&id, series.encode()?),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The sessions that started in the period, oldest first, without their series.
    ///
    /// # Errors
    ///
    /// Fails when the period is invalid, or SQLite fails, or a stored value cannot be read.
    pub fn sessions(&self, period: Period) -> Result<Vec<SessionRecord>, StoreError> {
        self.records(None, Some(period))
    }

    /// The sessions that ran at any time of the period, oldest first, without their series: also one
    /// that began before it and ended in it, after it or not yet. A session that is open ran until the
    /// service last reported being alive.
    ///
    /// One session can belong to several periods this way, so it is for showing what happened and not
    /// for adding periods up, which [`Store::sessions`] is for.
    ///
    /// # Errors
    ///
    /// Fails when the period is invalid, or SQLite fails, or a stored value cannot be read.
    pub fn sessions_during(&self, period: Period) -> Result<Vec<SessionRecord>, StoreError> {
        let (start, end) = period.bounds()?;
        let mut statement = self.conn.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM session
             WHERE started_at < ?2 AND (started_at >= ?1 OR coalesce(ended_at, ?3) > ?1)
             ORDER BY started_at, id"
        ))?;
        collect_records(statement.query((start, end, self.last_alive()?))?)
    }

    /// The sessions of one program that started in the period, or in all time, oldest first, without
    /// their series. Read one session's series with [`Store::session_series`].
    ///
    /// # Errors
    ///
    /// Fails when the period is invalid, or SQLite fails, or a stored value cannot be read.
    pub fn program_sessions(
        &self,
        program: &str,
        period: Option<Period>,
    ) -> Result<Vec<SessionRecord>, StoreError> {
        self.records(Some(program), period)
    }

    fn records(
        &self,
        program: Option<&str>,
        period: Option<Period>,
    ) -> Result<Vec<SessionRecord>, StoreError> {
        let (start, end) = bounds(period)?;
        let mut statement = self.conn.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM session
             WHERE (?1 IS NULL OR program = ?1) AND (?2 IS NULL OR started_at >= ?2) AND (?3 IS NULL OR started_at < ?3)
             ORDER BY started_at, id"
        ))?;
        collect_records(statement.query((program, start, end))?)
    }

    /// The 10 second series of one session, if it has one.
    ///
    /// # Errors
    ///
    /// Fails when SQLite fails or the stored series cannot be read.
    pub fn session_series(&self, session: Uuid) -> Result<Option<SessionSeries>, StoreError> {
        let data: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT data FROM session_series WHERE session = ?1",
                [session.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let mut skipped = 0;
        let series = data
            .map(|data| SessionSeries::decode(&data, &mut skipped))
            .transpose()?;
        warn_skipped(skipped);
        Ok(series)
    }

    /// Total and foreground time of every program that has sessions started in the period, or in all
    /// time, the longest first.
    ///
    /// # Errors
    ///
    /// Fails when the period is invalid, or SQLite fails, or a stored value cannot be read.
    pub fn programs(&self, period: Option<Period>) -> Result<Vec<ProgramTotals>, StoreError> {
        self.totals(None, period)
    }

    /// Total and foreground time of one program over the sessions that started in the period, or in all
    /// time. `None` when it has no such session.
    ///
    /// # Errors
    ///
    /// Fails when the period is invalid, or SQLite fails, or a stored value cannot be read.
    pub fn program_totals(
        &self,
        program: &str,
        period: Option<Period>,
    ) -> Result<Option<ProgramTotals>, StoreError> {
        Ok(self.totals(Some(program), period)?.into_iter().next())
    }

    fn totals(
        &self,
        only: Option<&str>,
        period: Option<Period>,
    ) -> Result<Vec<ProgramTotals>, StoreError> {
        let (start, end) = bounds(period)?;
        let last_alive = self.last_alive()?;
        let mut statement = self.conn.prepare(
            "SELECT program, kind, name, started_at, ended_at, foreground_seconds FROM session
             WHERE (?1 IS NULL OR program = ?1) AND (?2 IS NULL OR started_at >= ?2) AND (?3 IS NULL OR started_at < ?3)
             ORDER BY started_at, id",
        )?;
        let mut rows = statement.query((only, start, end))?;
        let mut by_program: BTreeMap<String, ProgramTotals> = BTreeMap::new();
        let mut skipped = 0;
        while let Some(row) = rows.next()? {
            let program: String = row.get(0)?;
            let (kind, started_at): (String, i64) = (row.get(1)?, row.get(3)?);
            let (ended_at, foreground): (Option<i64>, i64) = (row.get(4)?, row.get(5)?);
            // A kind that a newer version added is a session this version cannot tell.
            let Some(kind) = known_text::<ActivityKind>(&kind) else {
                skipped += 1;
                continue;
            };
            let started = from_ms(started_at)?;
            let totals = by_program
                .entry(program.clone())
                .or_insert_with(|| ProgramTotals {
                    program,
                    name: String::new(),
                    kind: ActivityKind::App,
                    sessions: 0,
                    seconds: 0.0,
                    foreground_seconds: 0.0,
                    first_started_at: started,
                    last_started_at: started,
                });
            totals.sessions += 1;
            totals.seconds += seconds(started_at, ended_at, last_alive);
            totals.foreground_seconds += foreground as f64;
            // Sessions arrive oldest first, so the last one names the program.
            totals.last_started_at = started;
            totals.name = row.get(2)?;
            totals.kind = kind;
        }
        warn_skipped(skipped);
        let mut totals: Vec<ProgramTotals> = by_program.into_values().collect();
        totals.sort_by(|a, b| {
            b.seconds
                .total_cmp(&a.seconds)
                .then_with(|| a.program.cmp(&b.program))
        });
        Ok(totals)
    }

    /// One metric across the sessions of a program, oldest first, to see how it moves between sessions.
    /// Sessions that did not measure the metric are left out.
    ///
    /// # Errors
    ///
    /// Fails when the period is invalid, or SQLite fails, or a stored value cannot be read.
    pub fn metric_trend(
        &self,
        program: &str,
        metric: Metric,
        label: Option<&str>,
        period: Option<Period>,
    ) -> Result<Vec<SessionPoint>, StoreError> {
        let last_alive = self.last_alive()?;
        let mut points = Vec::new();
        for record in self.program_sessions(program, period)? {
            let Some(series) = find_series(&record.session.stats, metric, label) else {
                continue;
            };
            let started_at = to_ms(record.session.started_at)?;
            points.push(SessionPoint {
                session: record.session.id,
                started_at: record.session.started_at,
                seconds: seconds(
                    started_at,
                    record.session.ended_at.map(to_ms).transpose()?,
                    last_alive,
                ),
                foreground_seconds: record.detail.foreground_seconds,
                program_version: record.detail.program_version,
                driver_version: record.detail.driver_version,
                system_version: record.detail.system_version,
                stats: series.judged().stats,
                p05: series.judged().p05,
                p95: series.judged().p95,
            });
        }
        Ok(points)
    }

    /// Compares one metric of a program between two selections of its sessions, such as two periods, two
    /// versions of the program, or two graphics drivers.
    ///
    /// # Errors
    ///
    /// Fails when a period is invalid, or SQLite fails, or a stored value cannot be read.
    pub fn compare_sessions(
        &self,
        program: &str,
        metric: Metric,
        label: Option<&str>,
        first: &Selection,
        second: &Selection,
    ) -> Result<SessionComparison, StoreError> {
        let (first, second) = (
            self.group(program, metric, label, first)?,
            self.group(program, metric, label, second)?,
        );
        let (change, percent) = mean_change(first.stats, second.stats);
        Ok(SessionComparison {
            first,
            second,
            mean_change: change,
            mean_change_percent: percent,
        })
    }

    fn group(
        &self,
        program: &str,
        metric: Metric,
        label: Option<&str>,
        selection: &Selection,
    ) -> Result<GroupStats, StoreError> {
        let (start, end) = bounds(selection.period)?;
        let last_alive = self.last_alive()?;
        let mut statement = self.conn.prepare(
            "SELECT started_at, ended_at, foreground_seconds, stats FROM session
             WHERE program = ?1
               AND (?2 IS NULL OR started_at >= ?2) AND (?3 IS NULL OR started_at < ?3)
               AND (?4 IS NULL OR program_version = ?4) AND (?5 IS NULL OR driver_version = ?5)
               AND (?6 IS NULL OR system_version = ?6)",
        )?;
        let mut rows = statement.query((
            program,
            start,
            end,
            &selection.program_version,
            &selection.driver_version,
            &selection.system_version,
        ))?;
        let mut group = GroupStats {
            sessions: 0,
            seconds: 0.0,
            foreground_seconds: 0.0,
            stats: None,
        };
        let mut skipped = 0;
        while let Some(row) = rows.next()? {
            let (started_at, ended_at, foreground): (i64, Option<i64>, i64) =
                (row.get(0)?, row.get(1)?, row.get(2)?);
            let stats = stats_from_text(&row.get::<_, String>(3)?, &mut skipped)?;
            group.sessions += 1;
            group.seconds += seconds(started_at, ended_at, last_alive);
            group.foreground_seconds += foreground as f64;
            if let Some(found) = find_series(&stats, metric, label) {
                let stats = found.judged().stats;
                match &mut group.stats {
                    Some(merged) => merged.merge(&stats),
                    none => *none = Some(stats),
                }
            }
        }
        warn_skipped(skipped);
        Ok(group)
    }

    /// When the service last reported being alive, which bounds a session that is still running.
    fn last_alive(&self) -> Result<Option<i64>, StoreError> {
        let text: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'heartbeat'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        text.map(|text| {
            text.parse()
                .map_err(|_| StoreError::Corrupt("heartbeat".to_owned()))
        })
        .transpose()
    }
}

/// The sessions of `rows`, without those that only a newer version can name.
fn collect_records(mut rows: Rows<'_>) -> Result<Vec<SessionRecord>, StoreError> {
    let mut records = Vec::new();
    let mut skipped = 0;
    while let Some(row) = rows.next()? {
        match record_from_row(row, &mut skipped)? {
            Some(record) => records.push(record),
            None => skipped += 1,
        }
    }
    warn_skipped(skipped);
    Ok(records)
}

fn find_series<'a>(
    stats: &'a [SeriesStats],
    metric: Metric,
    label: Option<&str>,
) -> Option<&'a SeriesStats> {
    stats
        .iter()
        .find(|series| series.metric == metric && series.label.as_deref() == label)
}
