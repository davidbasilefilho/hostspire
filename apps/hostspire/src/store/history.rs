//! Reading readings back: one series as it was sampled, or as the buckets of its minute rollups, and
//! the merged series of a period.
//!
//! Packed blocks and recent ticks are read together, so the answer does not depend on when
//! [`Store::pack`] last ran.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::OptionalExtension;
use serde::Serialize;
use time::Duration;

use super::blocks::{Aggregate, decode_aggregates, decode_points, decode_tick};
use super::instant::{DAY_MS, HOUR_MS, MINUTE_MS, floor, from_ms};
use super::precision::dequantise;
use super::query::Period;
use super::{Metric, OffsetDateTime, SeriesStats, Stats, Store, StoreError};

/// One reading of one series.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct SamplePoint {
    /// When it was read.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The reading, rounded to the resolution of its metric.
    pub value: f64,
}

/// The minute rollups of one series over a bucket of time, merged exactly.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Bucket {
    /// Start of the bucket, aligned to the start of the unix epoch, so buckets of an hour or a day are
    /// UTC hours and days.
    #[serde(with = "time::serde::rfc3339")]
    pub start: OffsetDateTime,
    /// Count, sum, minimum and maximum of the readings of the minutes in the bucket that fall in the period.
    pub stats: Stats,
}

/// Count, sum, minimum and maximum in whole steps. The sum is wide enough for a year of readings.
struct Fold {
    count: i128,
    sum: i128,
    min: i64,
    max: i64,
}

impl Fold {
    fn of(aggregate: &Aggregate) -> Fold {
        Fold {
            count: aggregate.count.into(),
            sum: aggregate.sum.into(),
            min: aggregate.min,
            max: aggregate.max,
        }
    }

    fn add(&mut self, aggregate: &Aggregate) {
        self.count += i128::from(aggregate.count);
        self.sum += i128::from(aggregate.sum);
        self.min = self.min.min(aggregate.min);
        self.max = self.max.max(aggregate.max);
    }

    fn stats(&self, scale: f64) -> Result<Stats, StoreError> {
        Ok(Stats {
            count: u64::try_from(self.count)
                .map_err(|_| StoreError::Corrupt("a negative count".to_owned()))?,
            sum: self.sum as f64 / scale,
            min: dequantise(self.min, scale),
            max: dequantise(self.max, scale),
        })
    }
}

fn add(folds: &mut HashMap<i64, Fold>, series: i64, aggregate: &Aggregate) {
    match folds.get_mut(&series) {
        Some(fold) => fold.add(aggregate),
        None => {
            folds.insert(series, Fold::of(aggregate));
        }
    }
}

impl Store {
    /// The readings of one metric and label in the period, oldest first, as they were sampled,
    /// rounded to the resolution of the metric. Raw readings are kept for the raw retention.
    ///
    /// # Errors
    ///
    /// Fails when the period is invalid, or SQLite fails, or a stored block cannot be read.
    pub fn samples(
        &self,
        metric: Metric,
        label: Option<&str>,
        period: Period,
    ) -> Result<Vec<SamplePoint>, StoreError> {
        let (start, end) = period.bounds()?;
        let Some((series, scale)) = self.find_series(metric, label)? else {
            return Ok(Vec::new());
        };
        let mut points: Vec<(i64, i64)> = Vec::new();

        let mut statement = self.conn.prepare(
            "SELECT data FROM sample_block WHERE series = ?1 AND hour >= ?2 AND hour < ?3 ORDER BY hour",
        )?;
        let mut rows = statement.query((series, floor(start, HOUR_MS), end))?;
        while let Some(row) = rows.next()? {
            let data: Vec<u8> = row.get(0)?;
            points.extend(
                decode_points(&data)?
                    .into_iter()
                    .filter(|p| p.at >= start && p.at < end)
                    .map(|p| (p.at, p.steps)),
            );
        }
        let mut statement = self
            .conn
            .prepare("SELECT at, data FROM tick WHERE at >= ?1 AND at < ?2 ORDER BY at")?;
        let mut rows = statement.query((start, end))?;
        while let Some(row) = rows.next()? {
            let (at, data): (i64, Vec<u8>) = (row.get(0)?, row.get(1)?);
            points.extend(
                decode_tick(&data)?
                    .into_iter()
                    .filter(|(id, _)| *id == series)
                    .map(|(_, steps)| (at, steps)),
            );
        }
        // Ticks of an hour that is not packed yet can be older than blocks of a later hour.
        points.sort_by_key(|(at, _)| *at);
        points
            .into_iter()
            .map(|(at, steps)| {
                Ok(SamplePoint {
                    at: from_ms(at)?,
                    value: dequantise(steps, scale),
                })
            })
            .collect()
    }

    /// One metric and label over the period as buckets of minute rollups, oldest first, such as a
    /// bucket of an hour for a month or of a day for a year. Buckets without readings are left out.
    ///
    /// A minute belongs to the period when it starts inside it, as in [`Store::summary`].
    ///
    /// # Errors
    ///
    /// Fails with [`StoreError::InvalidBucket`] unless `bucket` is a whole number of minutes, and
    /// when the period is invalid, or SQLite fails, or a stored block cannot be read.
    pub fn series_buckets(
        &self,
        metric: Metric,
        label: Option<&str>,
        period: Period,
        bucket: Duration,
    ) -> Result<Vec<Bucket>, StoreError> {
        let bucket_ms =
            i64::try_from(bucket.whole_milliseconds()).map_err(|_| StoreError::InvalidBucket)?;
        if bucket_ms <= 0 || bucket_ms % MINUTE_MS != 0 {
            return Err(StoreError::InvalidBucket);
        }
        let (lo, hi) = period.minute_bounds()?;
        let Some((series, scale)) = self.find_series(metric, label)? else {
            return Ok(Vec::new());
        };
        let mut buckets: BTreeMap<i64, Fold> = BTreeMap::new();
        self.for_each_minute(Some(series), lo, hi, |_, aggregate| {
            let start = floor(aggregate.minute, bucket_ms);
            match buckets.get_mut(&start) {
                Some(fold) => fold.add(&aggregate),
                None => {
                    buckets.insert(start, Fold::of(&aggregate));
                }
            }
            Ok(())
        })?;
        buckets
            .into_iter()
            .map(|(start, fold)| {
                Ok(Bucket {
                    start: from_ms(start)?,
                    stats: fold.stats(scale)?,
                })
            })
            .collect()
    }

    /// Count, sum, minimum and maximum of every series with minutes in `lo..hi`, and how many distinct
    /// minutes have data. `lo` and `hi` are the starts of minutes.
    pub(super) fn merged_series(
        &self,
        lo: i64,
        hi: i64,
    ) -> Result<(Vec<SeriesStats>, u64), StoreError> {
        let mut folds: HashMap<i64, Fold> = HashMap::new();
        let mut minutes: HashSet<i64> = HashSet::new();
        self.for_each_minute(None, lo, hi, |series, aggregate| {
            minutes.insert(aggregate.minute);
            add(&mut folds, series, &aggregate);
            Ok(())
        })?;

        let mut statement = self
            .conn
            .prepare("SELECT id, metric, label, scale FROM series")?;
        let mut rows = statement.query([])?;
        let mut series = Vec::new();
        while let Some(row) = rows.next()? {
            let (id, name, label, scale): (i64, String, String, f64) =
                (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
            let Some(fold) = folds.get(&id) else { continue };
            // A metric this build does not know was written by a newer one; leave it out.
            let Some(metric) = Metric::from_name(&name) else {
                continue;
            };
            series.push(SeriesStats {
                metric,
                label: (!label.is_empty()).then_some(label),
                stats: fold.stats(scale)?,
                p05: None,
                p95: None,
                foreground: None,
            });
        }
        series.sort_by(|a, b| (a.metric.name(), &a.label).cmp(&(b.metric.name(), &b.label)));
        Ok((series, minutes.len() as u64))
    }

    /// Calls `visit` with every minute aggregate that starts in `lo..hi`, of one series or of all:
    /// those of the packed rollup blocks, then the readings still in recent ticks as aggregates of one.
    fn for_each_minute(
        &self,
        only: Option<i64>,
        lo: i64,
        hi: i64,
        mut visit: impl FnMut(i64, Aggregate) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT series, day, data FROM rollup_block
             WHERE day >= ?1 AND day < ?2 AND (?3 IS NULL OR series = ?3)",
        )?;
        let mut rows = statement.query((floor(lo, DAY_MS), hi, only))?;
        while let Some(row) = rows.next()? {
            let (series, day, data): (i64, i64, Vec<u8>) = (row.get(0)?, row.get(1)?, row.get(2)?);
            for aggregate in decode_aggregates(day, &data)? {
                if aggregate.minute >= lo && aggregate.minute < hi {
                    visit(series, aggregate)?;
                }
            }
        }
        let mut statement = self
            .conn
            .prepare("SELECT at, data FROM tick WHERE at >= ?1 AND at < ?2")?;
        let mut rows = statement.query((lo, hi))?;
        while let Some(row) = rows.next()? {
            let (at, data): (i64, Vec<u8>) = (row.get(0)?, row.get(1)?);
            for (series, steps) in decode_tick(&data)? {
                if only.is_none_or(|only| only == series) {
                    visit(series, Aggregate::of(floor(at, MINUTE_MS), steps))?;
                }
            }
        }
        Ok(())
    }

    fn find_series(
        &self,
        metric: Metric,
        label: Option<&str>,
    ) -> Result<Option<(i64, f64)>, StoreError> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, scale FROM series WHERE metric = ?1 AND label = ?2",
                (metric.name(), label.unwrap_or("")),
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }
}
