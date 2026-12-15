//! Helpers shared by the tests.

use std::path::{Path, PathBuf};

use time::{Duration, macros::datetime};

use super::model::{Metric, OffsetDateTime, Reading, Sample, Session, Uuid};
use super::store::{SessionDetail, SessionRecord, Store};

/// A directory removed when dropped.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(label: &str) -> TempDir {
        let path =
            std::env::temp_dir().join(format!("hostspire-{label}-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn db(&self) -> PathBuf {
        self.0.join("hostspire.db")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Midnight of a fixed day, so tests read in hours and minutes from it.
pub const BASE: OffsetDateTime = datetime!(2026-03-02 00:00 UTC);

pub fn at(hours: i64, minutes: i64, seconds: i64) -> OffsetDateTime {
    BASE + Duration::hours(hours) + Duration::minutes(minutes) + Duration::seconds(seconds)
}

pub fn open(dir: &TempDir) -> Store {
    Store::open(dir.db()).unwrap()
}

pub fn reading(metric: Metric, label: Option<&str>, value: f64) -> Reading {
    Reading {
        metric,
        label: label.map(str::to_owned),
        value,
    }
}

/// A session of the program named by its executable, with nothing else known about it.
pub fn record(session: Session) -> SessionRecord {
    let detail = SessionDetail::new(session.activity.executable.clone());
    SessionRecord { session, detail }
}

pub fn sample(at: OffsetDateTime, readings: Vec<Reading>) -> Sample {
    Sample { at, readings }
}

/// A small deterministic generator, so a failing case can be replayed from its seed.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}
