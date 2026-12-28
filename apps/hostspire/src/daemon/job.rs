//! The contract that every background job follows.
//!
//! A job declares who it is and how it wants to be run, implements one step of work and, when it
//! holds something unsaved, how to finish. It never starts a thread, sleeps, retries or decides
//! to stop: the [`Supervisor`](super::Supervisor) owns the schedule, the time limit, the restarts
//! and the status of every job.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::ErrorCode;
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;

use crate::store::StoreError;

/// A future that can be moved between threads, which is what a job step returns.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The time of day, which tests replace to run months of the service in an instant.
pub trait Clock: Send + Sync {
    /// The current time in UTC.
    fn now(&self) -> OffsetDateTime;
}

/// The clock of the machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> OffsetDateTime {
        OffsetDateTime::now_utc()
    }
}

/// What the supervisor gives a job with each step.
#[derive(Clone)]
pub struct Context {
    /// Cancelled when the service is stopping. A step that can end early when it is, does.
    pub stop: CancellationToken,
    /// The time of day.
    pub clock: Arc<dyn Clock>,
}

/// How a job wants to be run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobSpec {
    /// The name of the job, the same in storage, in `status` and in the logs.
    pub name: &'static str,
    /// The time between the starts of two steps. A step that takes longer makes the starts it
    /// missed collapse into one that follows at once, instead of piling up; the schedule then goes
    /// on in step with the interval.
    pub interval: Duration,
    /// The longest a step, or the finishing, may take before it is ended and counted as failed.
    pub limit: Duration,
    /// Whether the service is not working properly until the job has worked once: it stays
    /// `starting` until then.
    pub essential: bool,
}

/// Why a step of a job failed. The supervisor logs it, counts it and tries again after a delay.
#[derive(Debug, thiserror::Error)]
pub enum JobError {
    /// Storage failed. When it cannot be used at all the service stops; see
    /// [`JobError::is_fatal`].
    #[error("storage failed: {0}")]
    Storage(#[from] StoreError),
    /// The work failed, with what was being done and what went wrong.
    #[error("{what}: {detail}")]
    Failed {
        /// What was being done, and what to do about it when a person can.
        what: &'static str,
        /// What went wrong, without paths or names.
        detail: String,
    },
    /// The step did not end within the time limit of the job, so it was ended.
    #[error("the step took longer than {seconds} s and was ended; it will be tried again")]
    TimedOut {
        /// The limit, in seconds.
        seconds: u64,
    },
    /// The step panicked. The job goes on, and no other job is affected.
    #[error("the step panicked: {message}; it will be tried again")]
    Panicked {
        /// What the panic said.
        message: String,
    },
}

impl JobError {
    /// A failure of `what` that went wrong as `detail` says.
    pub fn failed(what: &'static str, detail: impl std::fmt::Display) -> JobError {
        JobError::Failed {
            what,
            detail: detail.to_string(),
        }
    }

    /// Whether storage cannot be used at all: the file is not a database, cannot be opened, is
    /// read-only, the disk is full or fails, or a newer version wrote it. Only these end the
    /// service, and only when the job that met one is essential. Every other failure is one that
    /// can pass or that stays with its row or its job: another process holding the database, a
    /// value that cannot be stored, a row that cannot be read, a constraint, a schema that is
    /// older than this version.
    #[must_use]
    pub fn is_fatal(&self) -> bool {
        match self {
            JobError::Storage(error) => unusable(error),
            _ => false,
        }
    }

    /// Whether a failure that [`JobError::is_fatal`] comes from the disk, see [`is_of_the_disk`].
    pub(super) fn is_of_the_disk(&self) -> bool {
        match self {
            JobError::Storage(error) => is_of_the_disk(error),
            _ => false,
        }
    }
}

/// Whether `error` says that the database cannot be used at all, whatever is tried again.
pub(super) fn unusable(error: &StoreError) -> bool {
    match error {
        StoreError::NewerSchema { .. } => true,
        StoreError::Database(source) => source
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code)
            .is_some_and(|code| {
                matches!(
                    code,
                    ErrorCode::NotADatabase
                        | ErrorCode::CannotOpen
                        | ErrorCode::ReadOnly
                        | ErrorCode::DiskFull
                        | ErrorCode::SystemIoFailure
                )
            }),
        _ => false,
    }
}

/// Whether `error`, which says that the database cannot be used, comes from the disk and not from
/// the database or the program: it is full, fails or cannot be written. The previous version would
/// meet it too, so it is no reason to take an update back.
pub(super) fn is_of_the_disk(error: &StoreError) -> bool {
    let StoreError::Database(source) = error else {
        return false;
    };
    source
        .downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error_code)
        .is_some_and(|code| {
            matches!(
                code,
                ErrorCode::DiskFull | ErrorCode::ReadOnly | ErrorCode::SystemIoFailure
            )
        })
}

/// One thing the service does continuously.
pub trait Job: Send {
    /// How the job wants to be run.
    fn spec(&self) -> JobSpec;

    /// Does one step of work. The supervisor calls it at the interval of the job, never twice at
    /// the same time, and ends it at the time limit. A step that is ended or fails is called
    /// again later on the same job, so what it holds must survive that.
    fn step<'a>(&'a mut self, context: &'a Context) -> BoxFuture<'a, Result<(), JobError>>;

    /// Saves what the job holds when the service stops. The default has nothing to save.
    fn finish<'a>(&'a mut self, _context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async { Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::ffi;

    use super::*;

    fn sqlite(code: i32) -> StoreError {
        rusqlite::Error::SqliteFailure(ffi::Error::new(code), None).into()
    }

    // Mistake caught: a full or failing disk taken for a fault of the new version, which takes a
    // good update back and skips it for ever; or a database that only the new version cannot read
    // left to it, because it was taken for the disk.
    #[test]
    fn a_fault_of_the_disk_is_told_from_one_that_the_previous_version_may_not_have() {
        for code in [ffi::SQLITE_FULL, ffi::SQLITE_READONLY, ffi::SQLITE_IOERR] {
            let error = sqlite(code);
            assert!(unusable(&error) && is_of_the_disk(&error), "{error:?}");
        }
        for code in [ffi::SQLITE_NOTADB, ffi::SQLITE_CANTOPEN] {
            let error = sqlite(code);
            assert!(unusable(&error) && !is_of_the_disk(&error), "{error:?}");
        }
    }
}
