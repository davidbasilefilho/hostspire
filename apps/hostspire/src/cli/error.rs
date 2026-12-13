//! What can go wrong in the command line, and the exit code each failure ends with.

use std::io;

use crate::config::ConfigError;
use crate::exit::Exit;
use crate::paths::PathsError;
use crate::service;
use crate::store::StoreError;
use crate::sync::SyncError;

/// Why a command failed. Every message says what failed and what to do.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// The command line asks for something that cannot be done. The text says what to write instead.
    #[error("{0}")]
    Usage(String),
    /// A well-formed request about something that does not exist. The text says what to do next.
    #[error("{0}")]
    Missing(String),
    /// The folders of hostspire cannot be found.
    #[error(transparent)]
    Paths(#[from] PathsError),
    /// The configuration cannot be used.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The database cannot be used.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Synchronisation failed.
    #[error(transparent)]
    Sync(#[from] SyncError),
    /// The service cannot be installed or controlled.
    #[error(transparent)]
    Service(#[from] service::Error),
    /// A result cannot be encoded as JSON.
    #[error("the result cannot be encoded as JSON: {0}; run the command again without --json")]
    Json(#[from] serde_json::Error),
    /// A file or the output cannot be written.
    #[error("{action}: {source}")]
    Io {
        /// What was being done and what to check.
        action: &'static str,
        /// The cause.
        #[source]
        source: io::Error,
    },
    /// The reader of the output went away, as `head` does. This is not a failure.
    #[error("the output was closed")]
    Closed,
}

impl CliError {
    /// A request that cannot be done: `what` is wrong and `fix` says what to write instead.
    #[must_use]
    pub fn usage(what: impl AsRef<str>, fix: impl AsRef<str>) -> CliError {
        CliError::Usage(format!("{}; {}", what.as_ref(), fix.as_ref()))
    }

    /// A request about something that does not exist: `what` is missing and `next` says what to do.
    #[must_use]
    pub fn missing(what: impl AsRef<str>, next: impl AsRef<str>) -> CliError {
        CliError::Missing(format!("{}; {}", what.as_ref(), next.as_ref()))
    }

    /// How the process ends because of this error.
    #[must_use]
    pub fn exit(&self) -> Exit {
        match self {
            CliError::Usage(_) => Exit::Usage,
            CliError::Config(_) => Exit::Configuration,
            CliError::Store(
                StoreError::InvalidPeriod | StoreError::InvalidBucket | StoreError::TimeOutOfRange,
            ) => Exit::Usage,
            CliError::Store(StoreError::Busy(_)) => Exit::Failure,
            CliError::Store(_) | CliError::Paths(_) => Exit::Storage,
            CliError::Sync(SyncError::InvalidRemote(_)) => Exit::Usage,
            CliError::Sync(SyncError::Source(source)) => {
                match source.downcast_ref::<StoreError>() {
                    Some(StoreError::Busy(_)) | None => Exit::Failure,
                    Some(_) => Exit::Storage,
                }
            }
            CliError::Closed => Exit::Success,
            CliError::Missing(_)
            | CliError::Sync(_)
            | CliError::Service(_)
            | CliError::Json(_)
            | CliError::Io { .. } => Exit::Failure,
        }
    }

    /// What git or the GitHub CLI printed, for a person who asked for more detail.
    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        match self {
            CliError::Sync(error) => error.detail(),
            _ => None,
        }
    }
}
