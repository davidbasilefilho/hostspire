//! Questions about a period and the comparison of two periods.

use std::collections::BTreeMap;

use serde::Serialize;

use super::instant::{MINUTE_MS, floor, to_ms};
use super::records::{event_from_row, known_text, warn_skipped};
use super::{
    ActivityKind, Event, EventKind, Metric, OffsetDateTime, SeriesStats, Severity, Stats, Store,
    StoreError,
};

/// A span of time, from `start` included to `end` excluded.
///
/// Rollups are minute buckets, and a bucket belongs to the period when the minute it starts at lies
/// inside it. Sessions belong to the period they started in, and events to the one they happened in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Period {
    /// First instant of the period.
    #[serde(with = "time::serde::rfc3339")]
    pub start: OffsetDateTime,
    /// First instant after the period.
    #[serde(with = "time::serde::rfc3339")]
    pub end: OffsetDateTime,
}

impl Period {
    /// A period that ends after it starts.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::InvalidPeriod`] when `end` is not after `start`.
    pub fn new(start: OffsetDateTime, end: OffsetDateTime) -> Result<Period, StoreError> {
        if end > start {
            Ok(Period { start, end })
        } else {
            Err(StoreError::InvalidPeriod)
        }
    }

    /// The period as `[start, end)` in unix milliseconds.
    pub(super) fn bounds(&self) -> Result<(i64, i64), StoreError> {
        Period::new(self.start, self.end)?;
        Ok((to_ms(self.start)?, to_ms(self.end)?))
    }

    /// The first minute that starts inside the period and the first that starts after it, which is
    /// how rollups belong to a period.
    pub(super) fn minute_bounds(&self) -> Result<(i64, i64), StoreError> {
        let (start, end) = self.bounds()?;
        Ok((
            floor(start.saturating_add(MINUTE_MS - 1), MINUTE_MS),
            floor(end.saturating_add(MINUTE_MS - 1), MINUTE_MS),
        ))
    }
}

/// Sessions of one kind that started in a period.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionTotals {
    /// What the sessions were for.
    pub kind: ActivityKind,
    /// How many sessions started.
    pub sessions: u64,
    /// Total length of the sessions that have ended, in seconds.
    pub seconds: f64,
    /// How many ended in a crash or hang of the application.
    pub crashed: u64,
    /// How many were cut short by the machine or the service stopping.
    pub interrupted: u64,
}

/// Events of one kind in a period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventTotals {
    /// What happened.
    pub kind: EventKind,
    /// How many events of this kind.
    pub count: u64,
    /// The most severe of them.
    pub worst: Severity,
}

/// What one period looked like.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PeriodSummary {
    /// The period summarised.
    pub period: Period,
    /// How many distinct minutes have data, which tells how complete the period is.
    pub minutes: u64,
    /// Count, sum, minimum and maximum of every metric and label, merged exactly from the minute rollups.
    /// A percentile does not merge, so `p95` is always absent here.
    pub series: Vec<SeriesStats>,
    /// Sessions by kind.
    pub sessions: Vec<SessionTotals>,
    /// Events by kind.
    pub events: Vec<EventTotals>,
}

/// How one metric and label changed between two periods.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SeriesChange {
    /// What was measured.
    pub metric: Metric,
    /// Which instance of the metric, if it has several.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Statistics in the first period, absent when it has no reading.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first: Option<Stats>,
    /// Statistics in the second period, absent when it has no reading.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub second: Option<Stats>,
    /// Mean of the second period minus mean of the first; absent unless both have readings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean_change: Option<f64>,
    /// The same change as a percentage of the first mean; absent unless both have readings and the first mean is not zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean_change_percent: Option<f64>,
}

/// Two periods side by side, so a change can be judged by before and after.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Comparison {
    /// The first period, usually the earlier one.
    pub first: PeriodSummary,
    /// The second period.
    pub second: PeriodSummary,
    /// Every metric and label that has readings in at least one period.
    pub series: Vec<SeriesChange>,
}

impl Store {
    /// Summarises a period from the minute rollups, sessions and events.
    ///
    /// # Errors
    ///
    /// Fails when the period is invalid, or SQLite fails, or a stored value cannot be read.
    pub fn summary(&self, period: Period) -> Result<PeriodSummary, StoreError> {
        let (start, end) = period.bounds()?;
        let (lo, hi) = period.minute_bounds()?;
        let (series, minutes) = self.merged_series(lo, hi)?;
        Ok(PeriodSummary {
            period,
            minutes,
            series,
            sessions: self.session_totals(start, end)?,
            events: self.event_totals(start, end)?,
        })
    }

    /// Compares two periods.
    ///
    /// # Errors
    ///
    /// Fails when either period is invalid, or SQLite fails, or a stored value cannot be read.
    pub fn compare(&self, first: Period, second: Period) -> Result<Comparison, StoreError> {
        let (first, second) = (self.summary(first)?, self.summary(second)?);
        let mut merged: BTreeMap<(Metric, Option<String>), BeforeAfter> = BTreeMap::new();
        for series in &first.series {
            merged
                .entry((series.metric, series.label.clone()))
                .or_default()
                .0 = Some(series.stats);
        }
        for series in &second.series {
            merged
                .entry((series.metric, series.label.clone()))
                .or_default()
                .1 = Some(series.stats);
        }
        let series = merged
            .into_iter()
            .map(|((metric, label), (before, after))| {
                let (mean_change, mean_change_percent) = mean_change(before, after);
                SeriesChange {
                    metric,
                    label,
                    first: before,
                    second: after,
                    mean_change,
                    mean_change_percent,
                }
            })
            .collect();
        Ok(Comparison {
            first,
            second,
            series,
        })
    }

    /// The events that happened in the period, oldest first. An event of a kind or severity that a
    /// newer version added is left out; [`Store::events_with_skipped`] says how many.
    ///
    /// # Errors
    ///
    /// Fails when the period is invalid, or SQLite fails, or a stored value cannot be read.
    pub fn events(&self, period: Period) -> Result<Vec<Event>, StoreError> {
        let (events, skipped) = self.events_with_skipped(period)?;
        warn_skipped(skipped);
        Ok(events)
    }

    /// The events that happened in the period, oldest first, and how many were left out because their
    /// kind or severity is a name that a newer version added.
    ///
    /// # Errors
    ///
    /// Fails when the period is invalid, or SQLite fails, or a stored value cannot be read.
    pub fn events_with_skipped(&self, period: Period) -> Result<(Vec<Event>, usize), StoreError> {
        let (start, end) = period.bounds()?;
        let mut statement = self
            .conn
            .prepare("SELECT * FROM event WHERE at >= ?1 AND at < ?2 ORDER BY at, key")?;
        let mut rows = statement.query((start, end))?;
        let mut events = Vec::new();
        let mut skipped = 0;
        while let Some(row) = rows.next()? {
            match event_from_row(row)? {
                Some(event) => events.push(event),
                None => skipped += 1,
            }
        }
        Ok((events, skipped))
    }

    fn session_totals(&self, start: i64, end: i64) -> Result<Vec<SessionTotals>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT kind, count(*),
                    coalesce(sum(CASE WHEN ended_at IS NOT NULL THEN ended_at - started_at ELSE 0 END), 0),
                    sum(outcome = 'crashed'), sum(outcome = 'interrupted')
             FROM session WHERE started_at >= ?1 AND started_at < ?2 GROUP BY kind ORDER BY kind",
        )?;
        let mut rows = statement.query((start, end))?;
        let mut totals = Vec::new();
        let mut skipped = 0;
        while let Some(row) = rows.next()? {
            let kind: String = row.get(0)?;
            // A kind that a newer version added is a group this version cannot name.
            let Some(kind) = known_text::<ActivityKind>(&kind) else {
                skipped += 1;
                continue;
            };
            let milliseconds: i64 = row.get(2)?;
            totals.push(SessionTotals {
                kind,
                sessions: unsigned(row.get(1)?)?,
                seconds: milliseconds as f64 / 1000.0,
                crashed: unsigned(row.get(3)?)?,
                interrupted: unsigned(row.get(4)?)?,
            });
        }
        warn_skipped(skipped);
        Ok(totals)
    }

    fn event_totals(&self, start: i64, end: i64) -> Result<Vec<EventTotals>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT kind, severity, count(*) FROM event WHERE at >= ?1 AND at < ?2 GROUP BY kind, severity",
        )?;
        let mut rows = statement.query((start, end))?;
        let mut by_kind: BTreeMap<String, EventTotals> = BTreeMap::new();
        let mut skipped = 0;
        while let Some(row) = rows.next()? {
            let kind: String = row.get(0)?;
            let severity: String = row.get(1)?;
            // A kind or severity that a newer version added is a group this version cannot name.
            let (Some(kind_value), Some(severity)) = (
                known_text::<EventKind>(&kind),
                known_text::<Severity>(&severity),
            ) else {
                skipped += 1;
                continue;
            };
            let count = unsigned(row.get(2)?)?;
            let entry = by_kind.entry(kind).or_insert(EventTotals {
                kind: kind_value,
                count: 0,
                worst: severity,
            });
            entry.count += count;
            entry.worst = entry.worst.max(severity);
        }
        warn_skipped(skipped);
        Ok(by_kind.into_values().collect())
    }
}

/// SQLite integers are signed; counts are never negative unless the file was changed by something else.
pub(super) fn unsigned(value: i64) -> Result<u64, StoreError> {
    u64::try_from(value).map_err(|_| StoreError::Corrupt("a negative count".to_owned()))
}

/// The statistics of a series in the first and the second period of a comparison.
type BeforeAfter = (Option<Stats>, Option<Stats>);

/// How the mean moved from the first statistics to the second, absolutely and as a percentage of the first.
/// Each is absent unless it can be told: both sides need readings, and a percentage needs a first mean that is not zero.
pub(super) fn mean_change(
    before: Option<Stats>,
    after: Option<Stats>,
) -> (Option<f64>, Option<f64>) {
    let change = before
        .zip(after)
        .map(|(before, after)| after.mean() - before.mean());
    let percent = before
        .zip(change)
        .filter(|(before, _)| before.mean() != 0.0)
        .map(|(before, change)| change / before.mean().abs() * 100.0);
    (change, percent)
}
