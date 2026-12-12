//! The database schema and its forward-only migrations.

use rusqlite::Connection;

use super::StoreError;

/// Schema version 1. Times are unix milliseconds in UTC. Each table is documented where it is created.
const V1: &str = "
-- Small facts about the database and the service.
-- Keys: heartbeat (ms), clean_shutdown ('1' or '0'), boot (ms of the last boot seen), state (the life cycle
-- state of the service) and state_since (ms).
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

-- One row per metric and label; the label is '' when a metric has a single instance. scale is the steps per
-- unit every stored reading of the series is rounded to, fixed when the series is created.
CREATE TABLE series (
    id     INTEGER PRIMARY KEY,
    metric TEXT NOT NULL,
    label  TEXT NOT NULL,
    scale  REAL NOT NULL,
    UNIQUE (metric, label)
);

-- Readings as they arrive: one row per instant, committed on its own, holding the readings of every
-- series at that instant in the tick form of the blocks module. Only hours that are not packed yet
-- are here, so the table stays small.
CREATE TABLE tick (
    at   INTEGER PRIMARY KEY,
    data BLOB NOT NULL
);

-- The hours whose ticks were packed into sample blocks. Data that arrives late for one of them goes
-- straight into its blocks.
CREATE TABLE packed_hour (
    hour INTEGER PRIMARY KEY
);

-- One series over one UTC hour, the readings in whole steps. Kept for the raw retention.
CREATE TABLE sample_block (
    series INTEGER NOT NULL REFERENCES series (id),
    hour   INTEGER NOT NULL,
    data   BLOB NOT NULL,
    PRIMARY KEY (series, hour)
);

-- The minute rollups of one series over one UTC day: count, sum, minimum and maximum in whole steps,
-- which merge exactly into longer periods. Kept for the rollup retention.
CREATE TABLE rollup_block (
    series INTEGER NOT NULL REFERENCES series (id),
    day    INTEGER NOT NULL,
    data   BLOB NOT NULL,
    PRIMARY KEY (series, day)
);

-- The minute rollups of one series that are new since they were last handed to synchronisation,
-- grouped by the hour they belong to.
CREATE TABLE rollup_pending (
    hour   INTEGER NOT NULL,
    series INTEGER NOT NULL REFERENCES series (id),
    data   BLOB NOT NULL,
    PRIMARY KEY (hour, series)
);

-- Sessions of games, builds and applications. A program is the stable identity that makes the
-- sessions of one game or tool add up across updates and restarts. stats is a JSON array of
-- series statistics. foreground_seconds is the part of the session the program was in the foreground.
CREATE TABLE session (
    id                TEXT PRIMARY KEY,
    program           TEXT NOT NULL,
    kind              TEXT NOT NULL,
    name              TEXT NOT NULL,
    executable        TEXT NOT NULL,
    project           TEXT,
    started_at        INTEGER NOT NULL,
    ended_at          INTEGER,
    outcome           TEXT NOT NULL,
    foreground_seconds INTEGER NOT NULL DEFAULT 0,
    program_version   TEXT,
    driver_version    TEXT,
    system_version    TEXT,
    stats             TEXT NOT NULL,
    exported          INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX session_started ON session (started_at);
CREATE INDEX session_program ON session (program, started_at);
CREATE INDEX session_unexported ON session (ended_at) WHERE exported = 0 AND ended_at IS NOT NULL;

-- The 10 second series of the main metrics of a session, kept as long as the session, in the compact
-- binary form documented in the series module. It lives apart so listing sessions never reads it.
CREATE TABLE session_series (
    session TEXT PRIMARY KEY REFERENCES session (id),
    data    BLOB NOT NULL
) WITHOUT ROWID;

-- Stability events, unique by their deduplication key.
CREATE TABLE event (
    key        TEXT PRIMARY KEY,
    at         INTEGER NOT NULL,
    kind       TEXT NOT NULL,
    severity   TEXT NOT NULL,
    source     TEXT NOT NULL,
    summary    TEXT NOT NULL,
    executable TEXT,
    session    TEXT,
    exported   INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX event_at ON event (at);
CREATE INDEX event_unexported ON event (at) WHERE exported = 0;

-- Inventory history: one row per change. document is the JSON of the inventory.
CREATE TABLE inventory (
    id       INTEGER PRIMARY KEY,
    at       INTEGER NOT NULL,
    document TEXT NOT NULL,
    exported INTEGER NOT NULL DEFAULT 0
);

-- What each background job last reported, under the life cycle state names.
CREATE TABLE job (
    name         TEXT PRIMARY KEY,
    state        TEXT NOT NULL,
    since        INTEGER NOT NULL,
    last_success INTEGER,
    failures     INTEGER NOT NULL DEFAULT 0,
    last_error   TEXT
) WITHOUT ROWID;

-- Where each collector resumes reading its log.
CREATE TABLE cursor (
    collector TEXT PRIMARY KEY,
    value     TEXT NOT NULL
) WITHOUT ROWID;

-- Hour documents handed to synchronisation and not yet confirmed as published.
CREATE TABLE export_batch (
    hour     INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    document TEXT NOT NULL,
    PRIMARY KEY (hour, revision)
) WITHOUT ROWID;

-- The next revision number of each exported hour, so a number is never reused.
CREATE TABLE export_hour (
    hour          INTEGER PRIMARY KEY,
    next_revision INTEGER NOT NULL
);
";

/// Migrations in order. The schema version of a database is the number it has applied.
pub(super) const MIGRATIONS: &[&str] = &[V1];

/// Schema version this build reads and writes: the number of migrations.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

pub(super) fn user_version(conn: &Connection) -> Result<u32, StoreError> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    u32::try_from(version).map_err(|_| StoreError::Corrupt(format!("schema version {version}")))
}

/// Applies the migrations the database has not seen, all in one transaction, so a failure leaves it as it was.
pub(super) fn migrate(conn: &mut Connection, migrations: &[&str]) -> Result<(), StoreError> {
    let supported = u32::try_from(migrations.len()).unwrap_or(u32::MAX);
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // Read again under the write lock: another process may have migrated since the caller looked.
    let found = user_version(&tx)?;
    if found > supported {
        return Err(StoreError::NewerSchema { found, supported });
    }
    for (index, script) in migrations.iter().enumerate().skip(found as usize) {
        tx.execute_batch(script)?;
        tx.pragma_update(
            None,
            "user_version",
            u32::try_from(index + 1).unwrap_or(u32::MAX),
        )?;
    }
    tx.commit()?;
    if found < supported {
        tracing::info!(from = found, to = supported, "database migrated");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = ?1",
            [name],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
            == 1
    }

    /// Catches a migration applied twice, out of order, or one that drops data.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn migrations_apply_in_order_once_and_keep_data() {
        let mut conn = Connection::open_in_memory().unwrap();
        let first = "CREATE TABLE a (x INTEGER); INSERT INTO a VALUES (1);";
        let second = "ALTER TABLE a ADD COLUMN y INTEGER DEFAULT 7; CREATE TABLE b (z INTEGER);";

        migrate(&mut conn, &[first]).unwrap();
        assert_eq!(user_version(&conn).unwrap(), 1);
        assert!(!table_exists(&conn, "b"));

        migrate(&mut conn, &[first, second]).unwrap();
        assert_eq!(user_version(&conn).unwrap(), 2);
        assert!(table_exists(&conn, "b"));
        let kept: (i64, i64) = conn
            .query_row("SELECT x, y FROM a", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(kept, (1, 7));

        // Running again applies nothing, which would otherwise fail on the existing table.
        migrate(&mut conn, &[first, second]).unwrap();
        assert_eq!(user_version(&conn).unwrap(), 2);
    }

    /// Catches a half-applied migration left behind when a later step fails.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_failing_migration_leaves_the_database_as_it_was() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &["CREATE TABLE a (x INTEGER);"]).unwrap();

        let broken = "CREATE TABLE b (z INTEGER); THIS IS NOT SQL;";
        let result = migrate(&mut conn, &["CREATE TABLE a (x INTEGER);", broken]);

        assert!(matches!(result, Err(StoreError::Database(_))));
        assert_eq!(user_version(&conn).unwrap(), 1);
        assert!(!table_exists(&conn, "b"));
    }
}
