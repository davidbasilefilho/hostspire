use std::error::Error;

use rusqlite::ErrorCode;

/// Why a storage operation failed.
///
/// Storage does not retry on its own. [`StoreError::is_transient`] tells the caller whether trying
/// again later can succeed, so the one that schedules work decides when.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// The database was written by a newer hostspire than this one.
    #[error(
        "the database uses schema version {found}, newer than the version {supported} this hostspire \
         supports; upgrade hostspire to open it"
    )]
    NewerSchema {
        /// Schema version recorded in the database.
        found: u32,
        /// Newest schema version this build understands.
        supported: u32,
    },
    /// A read-only handle found a database the service has not migrated yet.
    #[error(
        "the database uses schema version {found} but this hostspire reads version {required}; start the \
         hostspire service once so it can migrate the database"
    )]
    OlderSchema {
        /// Schema version recorded in the database.
        found: u32,
        /// Schema version this build reads.
        required: u32,
    },
    /// A period whose end is not after its start.
    #[error("a period must end after it starts")]
    InvalidPeriod,
    /// A bucket that is not a positive whole number of minutes.
    #[error("a bucket must be a whole number of minutes, at least one")]
    InvalidBucket,
    /// A time that does not fit the stored millisecond range.
    #[error("the time is outside the range the database stores")]
    TimeOutOfRange,
    /// A session series that cannot be stored.
    #[error("the session series cannot be stored: {0}")]
    InvalidSeries(String),
    /// A stored value that cannot be read back, which means the database was changed by something else.
    #[error("the database holds an unreadable value: {0}")]
    Corrupt(String),
    /// Another process held the database for longer than a call waits. Trying again later can succeed.
    #[error("the database is in use by another process; try again in a moment")]
    Busy(#[source] Box<dyn Error + Send + Sync>),
    /// SQLite reported an error, such as a full disk or a file that is not a database.
    #[error("database error: {0}")]
    Database(#[source] Box<dyn Error + Send + Sync>),
}

impl StoreError {
    /// Whether the same call can succeed later without anything changing on this machine, which is
    /// the case only when another process held the database for too long.
    pub fn is_transient(&self) -> bool {
        matches!(self, StoreError::Busy(_))
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> StoreError {
        let busy = matches!(
            error.sqlite_error_code(),
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
        );
        if busy {
            StoreError::Busy(Box::new(error))
        } else {
            StoreError::Database(Box::new(error))
        }
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(error: serde_json::Error) -> StoreError {
        StoreError::Corrupt(error.to_string())
    }
}
