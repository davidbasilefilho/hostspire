//! SQLite storage, rollups and retention.
//!
//! One writer, the service, owns a [`Store`] opened with [`Store::open`]. Any other process, such as
//! the command line or the desktop app, reads the same file through [`Store::open_read_only`] while the
//! service writes: the database is in WAL mode, so readers see the last committed state and never block
//! the writer.
//!
//! # The database as a contract
//!
//! `PRAGMA user_version` is the schema version ([`SCHEMA_VERSION`]). Migrations only go forward, and a
//! database written by a newer version is refused with [`StoreError::NewerSchema`]. Times are unix
//! milliseconds in UTC. The tables are documented where the schema creates them. Readings live in compact
//! binary blocks that only this module decodes, so read them through the methods of [`Store`], never
//! through the tables.
//!
//! # Readings, blocks and rollups
//!
//! Each tick of readings is one small row, committed on its own ([`Store::record_samples`]). When an hour
//! has passed, [`Store::pack`] turns its ticks into one block per series and folds them into the minute
//! rollups of the day, in one transaction that deletes the ticks, so a reading is in exactly one place.
//! Data that arrives late for a packed hour is added to its blocks. Queries read blocks and ticks
//! together, so they never depend on when packing last ran.
//!
//! Every reading is rounded once, when it is stored, to the [`resolution`] of its metric. Rollups keep
//! count, sum, minimum and maximum as whole numbers of that resolution, so they merge into longer
//! periods exactly, in any order and grouping.
//!
//! # Handing data out and reading it all back
//!
//! [`Store::take_exports`] and [`Store::acknowledge`] hand closed hours to synchronisation exactly once,
//! a bounded amount at a time ([`MOST_EXPORT_HOURS`], [`MOST_EXPORT_BYTES`]), saying how much waits.
//! [`Store::preview_exports`] shows what the next hand-over holds and changes nothing, so it works on a
//! store opened for reading. [`Store::read`] walks everything stored over a period, one item at a time
//! and in bounded memory, for export and inspection.
//!
//! A database that a newer version also wrote may hold a metric, an event kind, a severity, an activity
//! kind or a session outcome that this version does not know. Such an entry is left out of what is read
//! or handed out, and counted where the call returns a count ([`Store::read`], [`Store::events_with_skipped`],
//! [`Exports::skipped`]) or logged where it does not; the rest of the read goes on.
//!
//! # Passive
//!
//! A `Store` starts no threads, timers or retries: each call does one step and returns. What to do after
//! a failure is for the caller, and [`StoreError::is_transient`] tells whether trying again can help.

mod blocks;
mod codec;
mod error;
mod export;
mod history;
mod ingest;
mod instant;
mod lifecycle;
mod precision;
mod programs;
mod query;
mod read;
mod records;
mod retention;
mod run;
mod schema;
mod series;

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use crate::model::{
    Activity, ActivityKind, Event, EventKind, HourDocument, Inventory, MachineDocument, Metric,
    MinuteRollup, OffsetDateTime, SYNC_FORMAT, Sample, SeriesStats, Session, SessionOutcome,
    Severity, Stats, Unit,
};
use rusqlite::{Connection, OpenFlags};

pub use error::StoreError;
pub use export::{
    ExportOptions, Exports, HourExport, InventoryExport, MOST_EXPORT_BYTES, MOST_EXPORT_HOURS,
    MOST_EXPORT_INVENTORIES,
};
pub use history::{Bucket, SamplePoint};
pub use lifecycle::{JobStatus, Lifecycle};
pub use precision::resolution;
pub use programs::{
    GroupStats, ProgramTotals, Selection, SessionComparison, SessionDetail, SessionExtras,
    SessionPoint, SessionRecord,
};
pub use query::{Comparison, EventTotals, Period, PeriodSummary, SeriesChange, SessionTotals};
pub use read::{ReadFilter, Stored};
pub use records::InventoryRecord;
pub use retention::{PruneReport, RetentionPolicy};
pub use run::PreviousRun;
pub use schema::SCHEMA_VERSION;
pub use series::{SessionSeries, Track};

/// How long a connection waits for another one to release a lock before it gives up.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The hostspire database.
///
/// A `Store` is not shared between threads; give each thread its own, and run it off the async threads.
pub struct Store {
    conn: Connection,
    series: ingest::SeriesIds,
}

impl Store {
    /// Opens the database for writing, creating it and applying the migrations it has not seen.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NewerSchema`] when a newer hostspire wrote the database, in which case the
    /// file is left untouched, and a database error when the file cannot be opened or migrated.
    pub fn open(path: impl AsRef<Path>) -> Result<Store, StoreError> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // Refuse before changing anything, including the journal mode.
        let found = schema::user_version(&conn)?;
        if found > SCHEMA_VERSION {
            return Err(StoreError::NewerSchema {
                found,
                supported: SCHEMA_VERSION,
            });
        }
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // With WAL, NORMAL cannot corrupt the database; a power cut may lose the last transactions,
        // which the design accepts, and it avoids a sync on every commit.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        schema::migrate(&mut conn, schema::MIGRATIONS)?;
        Ok(Store {
            conn,
            series: HashMap::new(),
        })
    }

    /// Opens an existing database for reading only. It never migrates and never blocks the service.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NewerSchema`] for a database written by a newer hostspire and
    /// [`StoreError::OlderSchema`] for one the service has not migrated yet. Writing through a
    /// store opened this way fails with a database error.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Store, StoreError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let found = schema::user_version(&conn)?;
        if found > SCHEMA_VERSION {
            return Err(StoreError::NewerSchema {
                found,
                supported: SCHEMA_VERSION,
            });
        }
        if found < SCHEMA_VERSION {
            return Err(StoreError::OlderSchema {
                found,
                required: SCHEMA_VERSION,
            });
        }
        Ok(Store {
            conn,
            series: HashMap::new(),
        })
    }

    /// The schema version recorded in the database.
    ///
    /// # Errors
    ///
    /// Fails when SQLite fails.
    pub fn schema_version(&self) -> Result<u32, StoreError> {
        schema::user_version(&self.conn)
    }
}
