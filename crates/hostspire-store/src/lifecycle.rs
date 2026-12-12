//! The state of the service and of each of its jobs, as `hostspire status` reports them.
//!
//! The store only keeps what the supervisor tells it, so any process that opens the database reads
//! the same states, under the same names, as the daemon logs and `--json` prints.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::instant::{from_ms, to_ms};
use super::records::{from_text, to_text};
use super::run::{get_meta, get_ms, set_meta};
use super::{OffsetDateTime, Store, StoreError};

/// What the service, or one of its jobs, is doing. The names are the ones of the life cycle in the design.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    /// Taking the instance lock, loading the configuration, opening storage or starting the jobs.
    Starting,
    /// Working.
    Running,
    /// Working with something failing: for the service, some job is failing.
    Degraded,
    /// Cancelling the jobs, closing sessions and saving.
    Stopping,
    /// Not running.
    Stopped,
}

/// What one job reports about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobStatus {
    /// The job's name, the same in storage, in `status` and in the logs.
    pub name: String,
    /// What the job is doing.
    pub state: Lifecycle,
    /// When it entered this state.
    #[serde(with = "time::serde::rfc3339")]
    pub since: OffsetDateTime,
    /// When one of its steps last worked, if one ever did.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub last_success: Option<OffsetDateTime>,
    /// How many of its steps have failed since the service started.
    pub failures: u64,
    /// What went wrong the last time, which must not contain a secret or a personal path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Stores the state of the service in the caller's transaction.
pub(super) fn set_state(
    conn: &Connection,
    state: Lifecycle,
    at: OffsetDateTime,
) -> Result<(), StoreError> {
    set_meta(conn, "state", &to_text(&state)?)?;
    set_meta(conn, "state_since", &to_ms(at)?.to_string())
}

impl Store {
    /// Records the state of the service, which [`Store::start_run`] and [`Store::finish_run`] also set
    /// to `starting` and `stopped`.
    ///
    /// # Errors
    ///
    /// Fails when the time is out of range or SQLite fails.
    pub fn set_state(&mut self, state: Lifecycle, at: OffsetDateTime) -> Result<(), StoreError> {
        set_state(&self.conn, state, at)
    }

    /// The state of the service and since when, or `None` for a database no service has used.
    ///
    /// After a crash this is the state the service was in when it died, so compare
    /// [`Store::heartbeat_at`] with the time before believing a `running` service is alive.
    ///
    /// # Errors
    ///
    /// Fails when SQLite fails or the stored state is not one this build knows.
    pub fn state(&self) -> Result<Option<(Lifecycle, OffsetDateTime)>, StoreError> {
        let (Some(state), Some(since)) = (
            get_meta(&self.conn, "state")?,
            get_ms(&self.conn, "state_since")?,
        ) else {
            return Ok(None);
        };
        Ok(Some((from_text(&state)?, from_ms(since)?)))
    }

    /// The last time the service reported being alive.
    ///
    /// # Errors
    ///
    /// Fails when SQLite fails or the stored time cannot be read.
    pub fn heartbeat_at(&self) -> Result<Option<OffsetDateTime>, StoreError> {
        get_ms(&self.conn, "heartbeat")?.map(from_ms).transpose()
    }

    /// Stores what a job reports, replacing what it reported before.
    ///
    /// # Errors
    ///
    /// Fails when a time is out of range or SQLite fails.
    pub fn set_job(&mut self, job: &JobStatus) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO job (name, state, since, last_success, failures, last_error) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (name) DO UPDATE SET
                 state = excluded.state, since = excluded.since, last_success = excluded.last_success,
                 failures = excluded.failures, last_error = excluded.last_error",
            (
                &job.name,
                to_text(&job.state)?,
                to_ms(job.since)?,
                job.last_success.map(to_ms).transpose()?,
                i64::try_from(job.failures).map_err(|_| StoreError::Corrupt("failure count".to_owned()))?,
                &job.last_error,
            ),
        )?;
        Ok(())
    }

    /// What every job last reported, by name.
    ///
    /// # Errors
    ///
    /// Fails when SQLite fails or a stored value cannot be read.
    pub fn jobs(&self) -> Result<Vec<JobStatus>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT name, state, since, last_success, failures, last_error FROM job ORDER BY name",
        )?;
        let mut rows = statement.query([])?;
        let mut jobs = Vec::new();
        while let Some(row) = rows.next()? {
            let state: String = row.get(1)?;
            let last_success: Option<i64> = row.get(3)?;
            let failures: i64 = row.get(4)?;
            jobs.push(JobStatus {
                name: row.get(0)?,
                state: from_text(&state)?,
                since: from_ms(row.get(2)?)?,
                last_success: last_success.map(from_ms).transpose()?,
                failures: u64::try_from(failures)
                    .map_err(|_| StoreError::Corrupt("failure count".to_owned()))?,
                last_error: row.get(5)?,
            });
        }
        Ok(jobs)
    }
}
