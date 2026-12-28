//! The retention that is promised fits in the disk that is promised. A measurement, not a regression
//! test of behaviour, so it runs only on request, in release mode:
//! `cargo test -p hostspire --test store --release -- --ignored footprint --nocapture`

use std::time::Instant;

use rusqlite::Connection;
use time::Duration;

use super::common::{Rng, TempDir, at, open, reading};
use super::model::{Metric, Sample};
use super::store::Period;

const DAY_MS: i64 = 86_400_000;
const TICKS: i64 = 43_200;

/// Sixty series sampled every 2 seconds: the busy kinds a machine has, each moving the way it does.
struct Machine {
    rng: Rng,
    state: Vec<f64>,
    /// Every reading is white noise over the whole range of its kind, which nothing predicts and nothing
    /// compresses: the worst a real machine could do.
    worst: bool,
}

impl Machine {
    fn new(seed: u64, worst: bool) -> Machine {
        Machine {
            rng: Rng::new(seed),
            state: vec![0.0; 60],
            worst,
        }
    }

    fn tick(&mut self, index: i64) -> Sample {
        let mut readings = Vec::with_capacity(60);
        for series in 0..60usize {
            let jitter = self.rng.below(2_001) as f64 / 1_000.0 - 1.0;
            let value = &mut self.state[series];
            let (metric, label, next) = match series {
                // Core load: noisy, anywhere from idle to busy.
                0..20 => (
                    Metric::CpuCoreUtil,
                    series.to_string(),
                    (*value + jitter * 12.0).clamp(0.0, 100.0),
                ),
                // Temperatures: slow, with a little noise.
                20..30 => (
                    Metric::SensorTemp,
                    series.to_string(),
                    (*value * 0.999 + 45.0 * 0.001 + jitter * 0.3).clamp(25.0, 95.0),
                ),
                // Clocks: steady between a few levels.
                30..40 => {
                    let level = [800.0, 2_400.0, 4_200.0, 4_900.0]
                        [((index / 600 + series as i64) % 4) as usize];
                    (
                        Metric::CpuCoreClock,
                        series.to_string(),
                        level + (jitter * 20.0).round(),
                    )
                }
                // Free space: falls slowly and in steps.
                40..50 => (
                    Metric::DiskFree,
                    series.to_string(),
                    5e11 - (index / 90) as f64 * 3e6 * (series as f64 - 39.0),
                ),
                // Network: mostly a trickle, now and then a burst.
                _ => {
                    let burst = if self.rng.below(50) == 0 { 4e7 } else { 0.0 };
                    (
                        Metric::NetReceive,
                        series.to_string(),
                        (jitter.abs() * 3_000.0 + burst).round(),
                    )
                }
            };
            let next = if self.worst {
                range(series).0
                    + self.rng.below(1_000_001) as f64 / 1e6 * (range(series).1 - range(series).0)
            } else {
                next
            };
            *value = next;
            // A reading is missing now and then.
            if self.rng.below(100) != 0 {
                readings.push(reading(metric, Some(&label), next));
            }
        }
        Sample {
            at: at(0, 0, 0) + Duration::seconds(2 * index),
            readings,
        }
    }
}

/// The span of values each kind of series moves in.
fn range(series: usize) -> (f64, f64) {
    match series {
        0..20 => (0.0, 100.0),
        20..30 => (25.0, 95.0),
        30..40 => (800.0, 5_000.0),
        40..50 => (0.0, 5e11),
        _ => (0.0, 4e7),
    }
}

fn size(conn: &Connection) -> (i64, i64) {
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let pages: i64 = conn
        .query_row("PRAGMA page_count", [], |row| row.get(0))
        .unwrap();
    let free: i64 = conn
        .query_row("PRAGMA freelist_count", [], |row| row.get(0))
        .unwrap();
    let page_size: i64 = conn
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .unwrap();
    (pages * page_size, (pages - free) * page_size)
}

fn megabytes(bytes: i64) -> f64 {
    bytes as f64 / 1_000_000.0
}

fn timed<T>(what: &str, work: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = work();
    println!("{what}: {:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
    result
}

#[test]
#[ignore = "a measurement of a simulated day and a year; run it on purpose"]
fn footprint_seven_days_of_samples_and_400_days_of_rollups_stay_under_half_a_gigabyte() {
    println!("-- a typical machine");
    measure(false);
    println!("-- the worst case, white noise in every reading");
    measure(true);
}

fn measure(worst: bool) {
    let dir = TempDir::new("footprint");
    let mut store = open(&dir);
    let mut machine = Machine::new(7, worst);

    let start = Instant::now();
    for index in 0..TICKS {
        store.record_samples(&[machine.tick(index)]).unwrap();
    }
    let write = start.elapsed();
    println!(
        "write: {:.3} ms a tick, {TICKS} ticks of about 60 readings, each committed on its own",
        write.as_secs_f64() * 1000.0 / TICKS as f64
    );

    let conn = Connection::open(dir.db()).unwrap();
    let (before_pack, _) = size(&conn);
    println!(
        "recent ticks only, one day not packed: {:.1} MB",
        megabytes(before_pack)
    );
    let packed = timed("pack the day", || store.pack(at(24, 0, 0)).unwrap());
    assert_eq!(packed, 24);
    let (file, used) = size(&conn);
    let sample_bytes: i64 = conn
        .query_row("SELECT sum(length(data)) FROM sample_block", [], |r| {
            r.get(0)
        })
        .unwrap();
    let rollup_bytes: i64 = conn
        .query_row("SELECT sum(length(data)) FROM rollup_block", [], |r| {
            r.get(0)
        })
        .unwrap();
    println!(
        "one day packed: {:.1} MB in use ({:.1} MB file); sample blocks hold {:.2} MB, rollup blocks {:.2} MB",
        megabytes(used),
        megabytes(file),
        megabytes(sample_bytes),
        megabytes(rollup_bytes)
    );

    // Seven days of samples and 400 days of rollups: the one simulated day, copied to the other days.
    // Blocks hold offsets from the start of their span, so a copy decodes exactly like the original.
    conn.execute_batch(&format!(
        "CREATE TEMP TABLE day_samples AS SELECT series, hour, data FROM sample_block;
         CREATE TEMP TABLE day_rollups AS SELECT series, day, data FROM rollup_block;
         WITH RECURSIVE k(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM k WHERE n < 6)
           INSERT INTO sample_block SELECT series, hour + n * {DAY_MS}, data FROM day_samples, k;
         WITH RECURSIVE k(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM k WHERE n < 399)
           INSERT INTO rollup_block SELECT series, day + n * {DAY_MS}, data FROM day_rollups, k;"
    ))
    .unwrap();
    let (file, used) = size(&conn);
    println!(
        "7 days of samples and 400 days of rollups: {:.1} MB in use ({:.1} MB file)",
        megabytes(used),
        megabytes(file)
    );
    assert!(
        used < 500_000_000,
        "{:.1} MB is over the 500 MB goal",
        megabytes(used)
    );
    drop(conn);

    let read = |days: i64| Period::new(at(0, 0, 0), at(0, 0, 0) + Duration::days(days)).unwrap();
    let core = Some("0");
    let day = timed("read one metric for a day, raw", || {
        store.samples(Metric::CpuCoreUtil, core, read(1)).unwrap()
    });
    println!("  {} readings", day.len());
    let month = timed("read one metric for a month, hourly buckets", || {
        store
            .series_buckets(Metric::CpuCoreUtil, core, read(30), Duration::hours(1))
            .unwrap()
    });
    println!("  {} buckets", month.len());
    let year = timed("read one metric for a year, daily buckets", || {
        store
            .series_buckets(Metric::CpuCoreUtil, core, read(365), Duration::days(1))
            .unwrap()
    });
    println!("  {} buckets", year.len());
    let minutes = timed("read one metric for a month, per minute", || {
        store
            .series_buckets(Metric::CpuCoreUtil, core, read(30), Duration::minutes(1))
            .unwrap()
    });
    println!("  {} buckets", minutes.len());
    timed("summarise every metric for a year", || {
        store.summary(read(365)).unwrap()
    });
}
