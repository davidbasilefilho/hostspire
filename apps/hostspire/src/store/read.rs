//! Walking everything stored over a period, one item at a time, for export and inspection.
//!
//! [`Store::read`] hands the raw readings that are still kept, the minute rollups, the sessions with
//! their series, the events and the inventories of a period to a callback, so exporting a year never
//! holds more than one hour or one day of one series, one session or one tick at a time, plus the
//! minutes of the readings that are not packed yet. Packed blocks and recent ticks are read together,
//! so the answer does not depend on when [`Store::pack`] last ran.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::ops::ControlFlow;

use rusqlite::Connection;
use serde::Serialize;

use super::blocks::{Aggregate, decode_aggregates, decode_points, decode_tick};
use super::instant::{DAY_MS, HOUR_MS, MINUTE_MS, floor, from_ms};
use super::precision::dequantise;
use super::programs::{SessionRecord, record_from_row};
use super::query::Period;
use super::records::event_from_row;
use super::series::SessionSeries;
use super::{Event, Inventory, Metric, OffsetDateTime, Stats, Store, StoreError};

/// Narrows what [`Store::read`] hands out. The default hands out everything.
///
/// Events and inventories describe the machine, not a measurement, and readings and minutes belong to
/// the machine, not to a program, so each filter leaves out what it cannot apply to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadFilter {
    /// Only this metric: its readings and minutes, and the tracks and statistics of the sessions.
    /// Events and inventories are left out.
    pub metric: Option<Metric>,
    /// Only the sessions of this program and the events that ended them. Readings, minutes and
    /// inventories are left out.
    pub program: Option<String>,
}

/// One thing the store holds, as [`Store::read`] hands it out.
///
/// In JSON an item has the names, real units and ISO 8601 times of the files of the data repository,
/// with the kind of item in `item`: `reading`, `minute`, `session` (the session and its detail side by
/// side, with its series), `event` or `inventory`. A label that is absent is left out.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "item", rename_all = "snake_case")]
pub enum Stored {
    /// A raw reading, rounded to the resolution of its metric. Raw readings are kept for the raw
    /// retention only.
    Reading {
        /// What is measured.
        metric: Metric,
        /// Which instance of the metric, such as a core or a sensor.
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// When it was read.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
        /// The reading, in the unit of the metric.
        value: f64,
    },
    /// The readings of one minute of one series, merged.
    Minute {
        /// What is measured.
        metric: Metric,
        /// Which instance of the metric, such as a core or a sensor.
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Start of the minute.
        #[serde(with = "time::serde::rfc3339")]
        minute: OffsetDateTime,
        /// Count, sum, minimum and maximum of the readings of the minute, in the unit of the metric.
        stats: Stats,
    },
    /// A session that started in the period, with its series when it has one.
    Session(Box<SessionRecord>),
    /// An event that happened in the period.
    Event(Box<Event>),
    /// An inventory recorded in the period.
    Inventory {
        /// When it was recorded.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
        /// What the machine was.
        inventory: Box<Inventory>,
    },
}

/// A series the walk follows.
struct Followed {
    id: i64,
    metric: Metric,
    label: Option<String>,
    scale: f64,
}

impl Followed {
    fn reading(&self, at: i64, steps: i64) -> Result<Stored, StoreError> {
        Ok(Stored::Reading {
            metric: self.metric,
            label: self.label.clone(),
            at: from_ms(at)?,
            value: dequantise(steps, self.scale),
        })
    }

    fn minute(&self, minute: &Aggregate) -> Result<Stored, StoreError> {
        Ok(Stored::Minute {
            metric: self.metric,
            label: self.label.clone(),
            minute: from_ms(minute.minute)?,
            stats: minute.stats(self.scale)?,
        })
    }
}

/// One walk over a period. Each step returns [`ControlFlow::Break`] once the caller has had enough.
struct Walk<'a, F> {
    conn: &'a Connection,
    filter: &'a ReadFilter,
    /// The period as `[start, end)`, for what has an instant.
    start: i64,
    end: i64,
    /// The minutes that start inside the period, for rollups.
    lo: i64,
    hi: i64,
    visit: F,
    /// How many things were left out because they hold names that a newer version added.
    skipped: usize,
}

impl<F: FnMut(Stored) -> ControlFlow<()>> Walk<'_, F> {
    fn emit(&mut self, item: Stored) -> ControlFlow<()> {
        (self.visit)(item)
    }

    fn run(&mut self) -> Result<(), StoreError> {
        let of_the_machine = self.filter.program.is_none();
        if of_the_machine {
            let followed = self.followed()?;
            if self.readings(&followed)?.is_break() || self.minutes(&followed)?.is_break() {
                return Ok(());
            }
        }
        if self.sessions()?.is_break() {
            return Ok(());
        }
        if self.filter.metric.is_none() {
            if self.events()?.is_break() {
                return Ok(());
            }
            if of_the_machine {
                return self.inventories();
            }
        }
        Ok(())
    }

    /// The series to read, in the order of their names and labels.
    fn followed(&self) -> Result<Vec<Followed>, StoreError> {
        let mut statement = self
            .conn
            .prepare("SELECT id, metric, label, scale FROM series")?;
        let mut rows = statement.query([])?;
        let mut followed = Vec::new();
        while let Some(row) = rows.next()? {
            let (id, name, label, scale): (i64, String, String, f64) =
                (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
            // A metric this build does not know was written by a newer one.
            let Some(metric) = Metric::from_name(&name) else {
                continue;
            };
            if self.filter.metric.is_some_and(|wanted| wanted != metric) {
                continue;
            }
            followed.push(Followed {
                id,
                metric,
                label: (!label.is_empty()).then_some(label),
                scale,
            });
        }
        followed.sort_by(|a, b| (a.metric.name(), &a.label).cmp(&(b.metric.name(), &b.label)));
        Ok(followed)
    }

    /// The raw readings: series by series from the packed blocks, then tick by tick from the recent ones.
    fn readings(&mut self, followed: &[Followed]) -> Result<ControlFlow<()>, StoreError> {
        let conn = self.conn;
        let mut statement = conn.prepare(
            "SELECT data FROM sample_block WHERE series = ?1 AND hour >= ?2 AND hour < ?3 ORDER BY hour",
        )?;
        for series in followed {
            let mut rows = statement.query((series.id, floor(self.start, HOUR_MS), self.end))?;
            while let Some(row) = rows.next()? {
                let data: Vec<u8> = row.get(0)?;
                for point in decode_points(&data)? {
                    if point.at >= self.start
                        && point.at < self.end
                        && self.emit(series.reading(point.at, point.steps)?).is_break()
                    {
                        return Ok(ControlFlow::Break(()));
                    }
                }
            }
        }

        let by_id: HashMap<i64, &Followed> = followed.iter().map(|s| (s.id, s)).collect();
        let mut statement =
            conn.prepare("SELECT at, data FROM tick WHERE at >= ?1 AND at < ?2 ORDER BY at")?;
        let mut rows = statement.query((self.start, self.end))?;
        while let Some(row) = rows.next()? {
            let (at, data): (i64, Vec<u8>) = (row.get(0)?, row.get(1)?);
            for (id, steps) in decode_tick(&data)? {
                if let Some(series) = by_id.get(&id)
                    && self.emit(series.reading(at, steps)?).is_break()
                {
                    return Ok(ControlFlow::Break(()));
                }
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// The minute rollups: series by series from the packed blocks, then those of the recent ticks,
    /// merged by series and minute.
    fn minutes(&mut self, followed: &[Followed]) -> Result<ControlFlow<()>, StoreError> {
        let conn = self.conn;
        let mut statement = conn.prepare(
            "SELECT day, data FROM rollup_block WHERE series = ?1 AND day >= ?2 AND day < ?3 ORDER BY day",
        )?;
        for series in followed {
            let mut rows = statement.query((series.id, floor(self.lo, DAY_MS), self.hi))?;
            while let Some(row) = rows.next()? {
                let (day, data): (i64, Vec<u8>) = (row.get(0)?, row.get(1)?);
                for minute in decode_aggregates(day, &data)? {
                    if minute.minute >= self.lo
                        && minute.minute < self.hi
                        && self.emit(series.minute(&minute)?).is_break()
                    {
                        return Ok(ControlFlow::Break(()));
                    }
                }
            }
        }

        // An hour is either packed or still in ticks, so these never repeat a minute of the blocks.
        let positions: HashMap<i64, usize> = followed
            .iter()
            .enumerate()
            .map(|(position, series)| (series.id, position))
            .collect();
        let mut folded: BTreeMap<(usize, i64), Aggregate> = BTreeMap::new();
        let mut statement = conn.prepare("SELECT at, data FROM tick WHERE at >= ?1 AND at < ?2")?;
        let mut rows = statement.query((self.lo, self.hi))?;
        while let Some(row) = rows.next()? {
            let (at, data): (i64, Vec<u8>) = (row.get(0)?, row.get(1)?);
            for (id, steps) in decode_tick(&data)? {
                let Some(&position) = positions.get(&id) else {
                    continue;
                };
                let reading = Aggregate::of(floor(at, MINUTE_MS), steps);
                match folded.entry((position, reading.minute)) {
                    Entry::Occupied(mut same) => same.get_mut().merge(&reading)?,
                    Entry::Vacant(slot) => {
                        slot.insert(reading);
                    }
                }
            }
        }
        for ((position, _), minute) in folded {
            if self.emit(followed[position].minute(&minute)?).is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// The sessions that started in the period, oldest first, one at a time with their series.
    fn sessions(&mut self) -> Result<ControlFlow<()>, StoreError> {
        let conn = self.conn;
        let mut statement = conn.prepare(
            "SELECT session.*, session_series.data AS series FROM session
             LEFT JOIN session_series ON session_series.session = session.id
             WHERE (?1 IS NULL OR session.program = ?1)
               AND session.started_at >= ?2 AND session.started_at < ?3
             ORDER BY session.started_at, session.id",
        )?;
        let mut rows = statement.query((self.filter.program.as_deref(), self.start, self.end))?;
        while let Some(row) = rows.next()? {
            let Some(mut record) = record_from_row(row, &mut self.skipped)? else {
                self.skipped += 1;
                continue;
            };
            let data: Option<Vec<u8>> = row.get("series")?;
            record.detail.series = data
                .map(|data| SessionSeries::decode(&data, &mut self.skipped))
                .transpose()?;
            if let Some(wanted) = self.filter.metric {
                record.session.stats.retain(|stats| stats.metric == wanted);
                if let Some(series) = &mut record.detail.series {
                    series.tracks.retain(|track| track.metric == wanted);
                }
            }
            if self.emit(Stored::Session(Box::new(record))).is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// The events of the period, oldest first, with those that ended a session of the program when
    /// one is asked for.
    fn events(&mut self) -> Result<ControlFlow<()>, StoreError> {
        let conn = self.conn;
        let mut statement = conn.prepare(
            "SELECT * FROM event WHERE at >= ?1 AND at < ?2
               AND (?3 IS NULL OR session IN (SELECT id FROM session WHERE program = ?3))
             ORDER BY at, key",
        )?;
        let mut rows = statement.query((self.start, self.end, self.filter.program.as_deref()))?;
        while let Some(row) = rows.next()? {
            let Some(event) = event_from_row(row)? else {
                self.skipped += 1;
                continue;
            };
            if self.emit(Stored::Event(Box::new(event))).is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// The inventories recorded in the period, oldest first.
    fn inventories(&mut self) -> Result<(), StoreError> {
        let conn = self.conn;
        let mut statement = conn.prepare(
            "SELECT at, document FROM inventory WHERE at >= ?1 AND at < ?2 ORDER BY at, id",
        )?;
        let mut rows = statement.query((self.start, self.end))?;
        while let Some(row) = rows.next()? {
            let (at, document): (i64, String) = (row.get(0)?, row.get(1)?);
            let inventory: Inventory = serde_json::from_str(&document)?;
            let item = Stored::Inventory {
                at: from_ms(at)?,
                inventory: Box::new(inventory),
            };
            if self.emit(item).is_break() {
                break;
            }
        }
        Ok(())
    }
}

impl Store {
    /// Hands everything stored in the period to `visit`, one item at a time, until it returns
    /// [`ControlFlow::Break`] or the period is done.
    ///
    /// The order is fixed: raw readings, then minute rollups, series by series in the order of their
    /// metric names and labels, oldest first within one series; then sessions that started in the
    /// period, then events, then inventories, each oldest first. What is held in memory is one hour or
    /// one day of one series, one session or one tick, and the minutes of the readings not packed yet,
    /// whatever the length of the period. The walk sees one snapshot of the database, so it is
    /// consistent while the service writes; a very long walk keeps the write-ahead log from being
    /// recycled until it ends.
    ///
    /// Raw readings exist only for the raw retention, and minute rollups belong to the period when the
    /// minute starts inside it, as in [`Store::summary`]. The `filter` narrows the walk.
    ///
    /// Returns how many things were left out because they hold a name that a newer version added to
    /// the database, such as a kind of event or a metric of a session. They are skipped one by one, so
    /// the rest is handed out all the same.
    ///
    /// # Errors
    ///
    /// Fails when the period is invalid, SQLite fails, or a stored value cannot be read. What was
    /// handed out before the failure stays handed out.
    pub fn read(
        &self,
        period: Period,
        filter: &ReadFilter,
        visit: impl FnMut(Stored) -> ControlFlow<()>,
    ) -> Result<usize, StoreError> {
        let (start, end) = period.bounds()?;
        let (lo, hi) = period.minute_bounds()?;
        let tx = self.conn.unchecked_transaction()?;
        let mut walk = Walk {
            conn: &tx,
            filter,
            start,
            end,
            lo,
            hi,
            visit,
            skipped: 0,
        };
        walk.run()?;
        Ok(walk.skipped)
    }
}
