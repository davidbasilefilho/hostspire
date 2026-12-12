//! Recording readings as they arrive, and packing them into blocks when their hour has passed.
//!
//! A tick is one row, committed on its own. When an hour has passed, [`Store::pack`] turns its ticks
//! into one sample block per series and folds them into the minute rollups of the day, in one
//! transaction that also deletes the ticks, so every reading is in exactly one place at any time:
//! in a tick until packed, in a block afterwards. Data that arrives late for a packed hour goes
//! straight into its blocks, which are reopened and supplemented without losing or repeating anything.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior};

use super::blocks::{
    Aggregate, Point, aggregate, decode_aggregates, decode_points, decode_tick, encode_aggregates,
    encode_points, encode_tick, merge_aggregates, merge_points,
};
use super::instant::{DAY_MS, HOUR_MS, floor, to_ms};
use super::precision::quantise;
use super::{Metric, Sample, Store, StoreError};

/// A series as the hot path needs it: its id and the scale its readings are rounded to.
#[derive(Debug, Clone, Copy)]
pub(super) struct SeriesRef {
    pub(super) id: i64,
    pub(super) scale: f64,
}

/// Series by metric and label, so the hot path does not query for them.
pub(super) type SeriesIds = HashMap<(Metric, String), SeriesRef>;

impl Store {
    /// Stores the readings of the samples, all or nothing.
    ///
    /// Each sample becomes one compact row, committed with the rest of the batch, so a crash loses
    /// nothing that was committed. A reading whose value is not finite is skipped, because an
    /// unavailable reading is absent, never zero. A reading already stored for the same instant,
    /// metric and label is skipped as well, so replaying a batch after a crash changes nothing, and
    /// so is the later of two readings of the same instant and series in one batch.
    ///
    /// Values are rounded to the resolution of their metric. Readings for an hour that was already
    /// packed are added to its blocks at once.
    ///
    /// # Errors
    ///
    /// Fails when a time is out of range or SQLite fails, in which case nothing of the batch is stored.
    pub fn record_samples(&mut self, samples: &[Sample]) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut created = SeriesIds::new();
        write_ticks(&tx, &self.series, &mut created, samples)?;
        tx.commit()?;
        // Only now are the new series known to be durable.
        self.series.extend(created);
        Ok(())
    }

    /// Packs the ticks of every hour that has ended by `now`: one sample block per series, the minute
    /// rollups folded into the day's blocks, and the ticks deleted, one hour per transaction.
    /// Returns how many hours were packed.
    ///
    /// Queries and exports give the same answers before and after, so how often to call this is a
    /// matter of how large the recent table may grow, not of correctness. Exporting packs first.
    ///
    /// # Errors
    ///
    /// Fails when a time is out of range or SQLite fails. Hours already packed stay packed.
    pub fn pack(&mut self, now: super::OffsetDateTime) -> Result<u64, StoreError> {
        let closed_before = floor(to_ms(now)?, HOUR_MS);
        let mut packed = 0;
        loop {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let oldest: Option<i64> = tx.query_row(
                "SELECT min(at) FROM tick WHERE at < ?1",
                [closed_before],
                |row| row.get(0),
            )?;
            let Some(oldest) = oldest else {
                return Ok(packed);
            };
            pack_hour(&tx, floor(oldest, HOUR_MS))?;
            tx.commit()?;
            packed += 1;
        }
    }
}

/// Writes the samples inside `tx`. New series go to `created`, not to the cache, because the
/// transaction may still roll back.
pub(super) fn write_ticks(
    tx: &Transaction<'_>,
    known: &SeriesIds,
    created: &mut SeriesIds,
    samples: &[Sample],
) -> Result<(), StoreError> {
    let mut insert = tx.prepare_cached(
        "INSERT INTO tick (at, data) VALUES (?1, ?2) ON CONFLICT (at) DO NOTHING",
    )?;
    let mut packed: HashMap<i64, bool> = HashMap::new();
    let mut late: BTreeMap<i64, BTreeMap<i64, Vec<Point>>> = BTreeMap::new();
    for sample in samples {
        let at = to_ms(sample.at)?;
        let mut readings: Vec<(i64, i64)> = Vec::with_capacity(sample.readings.len());
        for reading in &sample.readings {
            if !reading.value.is_finite() {
                continue;
            }
            let series = series_ref(
                tx,
                known,
                created,
                reading.metric,
                reading.label.as_deref().unwrap_or(""),
            )?;
            if let Some(steps) = quantise(reading.value, series.scale) {
                readings.push((series.id, steps));
            }
        }
        if readings.is_empty() {
            continue;
        }
        // Stable, so of two readings of one series the first stays.
        readings.sort_by_key(|(series, _)| *series);
        readings.dedup_by_key(|(series, _)| *series);

        let hour = floor(at, HOUR_MS);
        let is_packed = match packed.get(&hour) {
            Some(is_packed) => *is_packed,
            None => {
                let is_packed = tx
                    .query_row("SELECT 1 FROM packed_hour WHERE hour = ?1", [hour], |_| {
                        Ok(())
                    })
                    .optional()?
                    .is_some();
                packed.insert(hour, is_packed);
                is_packed
            }
        };
        if is_packed {
            for (series, steps) in readings {
                late.entry(hour)
                    .or_default()
                    .entry(series)
                    .or_default()
                    .push(Point { at, steps });
            }
        } else if insert.execute((at, encode_tick(&readings)))? == 0 {
            supplement_tick(tx, at, readings)?;
        }
    }
    for (hour, by_series) in late {
        add_to_blocks(tx, hour, by_series)?;
    }
    Ok(())
}

/// Adds the readings of series that the tick at `at` does not have yet.
fn supplement_tick(
    tx: &Transaction<'_>,
    at: i64,
    readings: Vec<(i64, i64)>,
) -> Result<(), StoreError> {
    let stored: Vec<u8> = tx.query_row("SELECT data FROM tick WHERE at = ?1", [at], |row| {
        row.get(0)
    })?;
    let mut merged = decode_tick(&stored)?;
    let before = merged.len();
    for (series, steps) in readings {
        if !merged.iter().any(|(known, _)| *known == series) {
            merged.push((series, steps));
        }
    }
    if merged.len() > before {
        merged.sort_by_key(|(series, _)| *series);
        tx.execute(
            "UPDATE tick SET data = ?2 WHERE at = ?1",
            (at, encode_tick(&merged)),
        )?;
    }
    Ok(())
}

/// Moves the ticks of one hour into blocks and deletes them.
pub(super) fn pack_hour(tx: &Transaction<'_>, hour: i64) -> Result<(), StoreError> {
    let mut by_series: BTreeMap<i64, Vec<Point>> = BTreeMap::new();
    {
        let mut statement =
            tx.prepare("SELECT at, data FROM tick WHERE at >= ?1 AND at < ?2 ORDER BY at")?;
        let mut rows = statement.query((hour, hour + HOUR_MS))?;
        while let Some(row) = rows.next()? {
            let at: i64 = row.get(0)?;
            let data: Vec<u8> = row.get(1)?;
            for (series, steps) in decode_tick(&data)? {
                by_series
                    .entry(series)
                    .or_default()
                    .push(Point { at, steps });
            }
        }
    }
    add_to_blocks(tx, hour, by_series)?;
    tx.execute(
        "DELETE FROM tick WHERE at >= ?1 AND at < ?2",
        (hour, hour + HOUR_MS),
    )?;
    Ok(())
}

fn load<T>(
    tx: &Transaction<'_>,
    sql: &str,
    keys: (i64, i64),
    decode: impl FnOnce(&[u8]) -> Result<Vec<T>, StoreError>,
) -> Result<Vec<T>, StoreError> {
    let data: Option<Vec<u8>> = tx.query_row(sql, keys, |row| row.get(0)).optional()?;
    data.map_or_else(|| Ok(Vec::new()), |data| decode(&data))
}

/// Supplements the blocks of `hour` with points of several series, each in time order. A point whose
/// instant a block already has is dropped; the others join the block, the day's rollups and the
/// rollups waiting to be exported.
fn add_to_blocks(
    tx: &Transaction<'_>,
    hour: i64,
    by_series: BTreeMap<i64, Vec<Point>>,
) -> Result<(), StoreError> {
    let day = floor(hour, DAY_MS);
    for (series, mut points) in by_series {
        points.sort_by_key(|point| point.at);
        points.dedup_by_key(|point| point.at);

        let existing = load(
            tx,
            "SELECT data FROM sample_block WHERE series = ?1 AND hour = ?2",
            (series, hour),
            decode_points,
        )?;
        let (merged, fresh) = merge_points(existing, &points);
        if fresh.is_empty() {
            continue;
        }
        tx.execute(
            "INSERT INTO sample_block (series, hour, data) VALUES (?1, ?2, ?3)
             ON CONFLICT (series, hour) DO UPDATE SET data = excluded.data",
            (series, hour, encode_points(&merged)?),
        )?;

        let minutes = aggregate(&fresh)?;
        fold_into(tx, "rollup_block", "day", series, day, &minutes)?;
        fold_into(tx, "rollup_pending", "hour", series, hour, &minutes)?;
    }
    tx.execute(
        "INSERT INTO packed_hour (hour) VALUES (?1) ON CONFLICT (hour) DO NOTHING",
        [hour],
    )?;
    Ok(())
}

/// Adds minute aggregates to the block of `series` at `base`, in `table` where `column` holds the span's start.
/// Both names are constants of this module, never input.
fn fold_into(
    tx: &Transaction<'_>,
    table: &str,
    column: &str,
    series: i64,
    base: i64,
    minutes: &[Aggregate],
) -> Result<(), StoreError> {
    let existing = load(
        tx,
        &format!("SELECT data FROM {table} WHERE series = ?1 AND {column} = ?2"),
        (series, base),
        |data| decode_aggregates(base, data),
    )?;
    let merged = merge_aggregates(existing, minutes)?;
    tx.execute(
        &format!(
            "INSERT INTO {table} (series, {column}, data) VALUES (?1, ?2, ?3)
             ON CONFLICT (series, {column}) DO UPDATE SET data = excluded.data"
        ),
        (series, base, encode_aggregates(base, &merged)?),
    )?;
    Ok(())
}

/// The series of a metric and label, created at the resolution of the metric when it is new.
fn series_ref(
    tx: &Transaction<'_>,
    known: &SeriesIds,
    created: &mut SeriesIds,
    metric: Metric,
    label: &str,
) -> Result<SeriesRef, StoreError> {
    let key = (metric, label.to_owned());
    if let Some(series) = known.get(&key).or_else(|| created.get(&key)) {
        return Ok(*series);
    }
    tx.execute(
        "INSERT INTO series (metric, label, scale) VALUES (?1, ?2, ?3) ON CONFLICT (metric, label) DO NOTHING",
        (metric.name(), label, super::precision::scale(metric)),
    )?;
    let series = tx.query_row(
        "SELECT id, scale FROM series WHERE metric = ?1 AND label = ?2",
        (metric.name(), label),
        |row| {
            Ok(SeriesRef {
                id: row.get(0)?,
                scale: row.get(1)?,
            })
        },
    )?;
    created.insert(key, series);
    Ok(series)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use rusqlite::Connection;
    use time::{Duration, macros::datetime};
    use uuid::Uuid;

    use super::*;

    const CRASH_DB: &str = "HOSTSPIRE_TEST_CRASH_DB";
    const HOUR: i64 = 1_772_445_600_000; // 2026-03-02 10:00 UTC

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path =
                std::env::temp_dir().join(format!("hostspire-crash-{}", Uuid::new_v4().simple()));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Samples every 7 seconds, so a batch spans several minutes and neighbours share a minute.
    fn batch(first: i64, count: i64) -> Vec<Sample> {
        (first..first + count)
            .map(|index| Sample {
                at: datetime!(2026-03-02 10:00 UTC) + Duration::seconds(index * 7),
                readings: serde_json::from_value(serde_json::json!([
                    { "metric": "cpu.util", "value": index as f64 / 8.0 },
                    { "metric": "cpu.core.util", "label": "0", "value": (index * 3) as f64 / 8.0 },
                    { "metric": "mem.used", "value": (index * 5_000_000) as f64 },
                ]))
                .unwrap(),
            })
            .collect()
    }

    /// Runs in the process that dies in the test below, and does nothing in an ordinary run.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn crash_before_commit_child() {
        let Some(db) = std::env::var_os(CRASH_DB) else {
            return; // an ordinary run of the tests, not the child
        };
        let mut store = Store::open(db).unwrap();
        // A one-page cache forces SQLite to write the uncommitted pages to the WAL before the crash.
        store.conn.pragma_update(None, "cache_size", 1).unwrap();
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        write_ticks(&tx, &store.series, &mut SeriesIds::new(), &batch(40, 40)).unwrap();
        pack_hour(&tx, HOUR).unwrap();
        std::process::abort();
    }

    /// Every table that holds readings, row by row.
    fn dump(db: &Path) -> Vec<String> {
        let conn = Connection::open(db).unwrap();
        let mut statement = conn
            .prepare(
                "SELECT 'series|' || id || '|' || metric || '|' || label || '|' || scale FROM series
                 UNION ALL SELECT 'tick|' || at || '|' || hex(data) FROM tick
                 UNION ALL SELECT 'packed|' || hour FROM packed_hour
                 UNION ALL SELECT 'samples|' || series || '|' || hour || '|' || hex(data) FROM sample_block
                 UNION ALL SELECT 'rollups|' || series || '|' || day || '|' || hex(data) FROM rollup_block
                 UNION ALL SELECT 'pending|' || series || '|' || hour || '|' || hex(data) FROM rollup_pending
                 ORDER BY 1",
            )
            .unwrap();
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The rollups of every day, and those waiting for export, are exactly the minute aggregates of the sample blocks.
    fn assert_rollups_match_blocks(db: &Path) {
        let conn = Connection::open(db).unwrap();
        let mut days: BTreeMap<(i64, i64), Vec<Aggregate>> = BTreeMap::new();
        let mut hours: BTreeMap<(i64, i64), Vec<Aggregate>> = BTreeMap::new();
        let mut statement = conn
            .prepare("SELECT series, hour, data FROM sample_block")
            .unwrap();
        for row in statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get::<_, Vec<u8>>(2)?))
            })
            .unwrap()
        {
            let (series, hour, data): (i64, i64, Vec<u8>) = row.unwrap();
            let minutes = aggregate(&decode_points(&data).unwrap()).unwrap();
            let day = days
                .remove(&(series, floor(hour, DAY_MS)))
                .unwrap_or_default();
            days.insert(
                (series, floor(hour, DAY_MS)),
                merge_aggregates(day, &minutes).unwrap(),
            );
            hours.insert((series, hour), minutes);
        }
        let read = |table: &str, column: &str| -> BTreeMap<(i64, i64), Vec<Aggregate>> {
            let mut statement = conn
                .prepare(&format!("SELECT series, {column}, data FROM {table}"))
                .unwrap();
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get::<_, Vec<u8>>(2)?))
                })
                .unwrap();
            rows.map(|row| {
                let (series, base, data): (i64, i64, Vec<u8>) = row.unwrap();
                ((series, base), decode_aggregates(base, &data).unwrap())
            })
            .collect()
        };
        assert_eq!(read("rollup_block", "day"), days);
        assert_eq!(read("rollup_pending", "hour"), hours);
    }

    /// Catches committed readings lost, or readings stored twice, when the process dies mid-batch and the batch is replayed.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_crash_between_write_and_commit_loses_no_committed_data_and_duplicates_none() {
        let dir = TempDir::new();
        let db = dir.0.join("crash.db");
        let (first, second) = (batch(0, 40), batch(40, 40));
        let mut store = Store::open(&db).unwrap();
        store.record_samples(&first).unwrap();
        let committed = dump(&db);
        drop(store);

        let module = module_path!()
            .split_once("::")
            .map_or(module_path!(), |(_, rest)| rest);
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("{module}::crash_before_commit_child"),
                "--test-threads=1",
            ])
            .env(CRASH_DB, &db)
            .status()
            .unwrap();
        assert!(!status.success(), "the child must die before it commits");

        // After the crash: what was committed is intact, and nothing of the half-written batch or the
        // half-done packing is there.
        let mut store = Store::open(&db).unwrap();
        assert_eq!(dump(&db), committed);

        // The caller was never told that the second batch was stored, so it replays from the start.
        store.record_samples(&first).unwrap();
        assert_eq!(
            dump(&db),
            committed,
            "committed readings are not stored twice"
        );
        store.record_samples(&second).unwrap();
        store.pack(datetime!(2026-03-02 11:00 UTC)).unwrap();
        // Packed data supplemented late, and replayed, must not change either.
        store.record_samples(&first).unwrap();

        let clean = TempDir::new();
        let clean_db = clean.0.join("clean.db");
        let mut reference = Store::open(&clean_db).unwrap();
        reference.record_samples(&first).unwrap();
        reference.record_samples(&second).unwrap();
        reference.pack(datetime!(2026-03-02 11:00 UTC)).unwrap();
        assert_eq!(
            dump(&db),
            dump(&clean_db),
            "the same as if nothing had crashed"
        );
        assert_rollups_match_blocks(&db);
    }
}
