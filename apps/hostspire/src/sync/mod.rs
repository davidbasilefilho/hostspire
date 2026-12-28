//! Git synchronisation between machines, with one branch per machine.
//!
//! One dedicated Git repository holds the data of many machines. `main` is written once by
//! [`Synchroniser::setup`] and holds a marker. Each machine writes only its own branch,
//! `machines/<id>`, by fast-forward and never by force, so there is nothing to merge and nothing to
//! conflict. An hour file is immutable once published.
//!
//! The service's clone has no checked-out files. Documents are written as plain JSON straight into Git
//! objects ([`Synchroniser::publish`]) and read from objects ([`Synchroniser::documents`]). Other
//! machines are fetched only on request ([`Synchroniser::machines`], [`Synchroniser::pull`]), without
//! their history, and nothing from the remote is written as a file.
//!
//! The module is passive: every method does one pass and returns. It starts no thread that outlives a
//! call, sleeps and keeps no timer. The daemon's supervisor owns the schedule, the delay after a failure
//! ([`SyncError::is_retryable`], [`Outcome::needs_retry`]), the time limit of a step and its
//! cancellation ([`Cancel`]).
//!
//! Documents travel between the store and this module through [`Source`], a small trait that an
//! adapter implements, so neither module knows the other. Git runs as a child process with no
//! prompts, hooks, file system monitor or personal identity; the remote address is checked after
//! `insteadOf` rewrites, and credentials and addresses never reach an error, a log or the stored
//! state.

mod documents;
mod engine;
mod error;
mod git;
mod github;
mod identity;
mod pull;
mod redact;
mod remote;

use crate::model::{
    Event, HourDocument, Inventory, MachineDocument, Metric, MinuteRollup, OffsetDateTime,
    SYNC_FORMAT, SeriesStats, Session, Stats, Uuid,
};

pub use documents::{
    Document, HourFile, InventoryFile, Pending, Published, Skipped, Source, preview,
};
pub use engine::{Config, Outcome, Setup, Synchroniser};
pub use error::SyncError;
pub use git::Cancel;
pub use github::create_private_repository;
pub use identity::{Identity, display_name, fingerprint};
pub use pull::{MachineInfo, Pulled, ReadReport, Selection};
pub use remote::check_remote;

/// The name synchronisation goes by as a job: the service and the commands that publish by hand
/// record and show it under this one name.
pub const JOB: &str = "sync";
