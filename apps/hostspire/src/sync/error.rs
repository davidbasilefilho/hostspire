//! The errors of synchronisation.

use thiserror::Error;

/// Why a synchronisation command failed.
///
/// Messages say what failed and what to do, and never hold an address or a credential: what git or `gh`
/// printed is kept apart in [`SyncError::detail`], with credentials and addresses hidden, for a person who
/// asks for details. Being offline is not an error for a publication; see
/// [`Outcome::Offline`](super::Outcome::Offline). Commands that ask for the remote, such as `sync setup`
/// and `sync pull`, report it as [`SyncError::Offline`].
#[derive(Debug, Error)]
pub enum SyncError {
    /// The remote address breaks a rule for remotes. The address is never repeated, because it could
    /// hold a credential.
    #[error("the remote address is not accepted: {0}")]
    InvalidRemote(&'static str),
    /// The remote repository has content that is not hostspire data, so nothing was written to it.
    #[error(
        "the remote repository already has content that is not hostspire data (its `main` branch has no \
         .hostspire-data marker); use an empty repository"
    )]
    ForeignRemote,
    /// The remote holds data of a newer format than this version reads.
    #[error(
        "the remote holds data of format {found}, newer than the {supported} this version reads; upgrade hostspire"
    )]
    NewerFormat {
        /// The format named by the marker or the file.
        found: u32,
        /// The newest format this version reads.
        supported: u32,
    },
    /// The remote has no marker yet: `sync setup` has not been run for it.
    #[error("the remote repository is empty; run `sync setup` first")]
    NotSetUp,
    /// A path that is already published would change. Nothing was overwritten and nothing was pushed.
    #[error("a published file would change, so nothing was published: {path}")]
    Diverged {
        /// The path of the file on the branch of this machine.
        path: String,
    },
    /// The remote refuses pushes to the branch of this machine by policy. It is never forced.
    #[error(
        "the remote refuses pushes to the branch of this machine; allow it to push machines/* branches"
    )]
    PushRefused,
    /// The data of a machine was asked for but was never pulled.
    #[error("the machine was not pulled; run `sync pull` for it first")]
    NotPulled,
    /// The remote could not be reached, for a command that asked for the remote.
    #[error("the remote could not be reached; try again when the network is back")]
    Offline,
    /// The remote refused the credentials.
    #[error(
        "the remote refused the credentials; sign in with the git credential helper or an ssh key"
    )]
    Authentication,
    /// Another synchronisation is running in the same folder.
    #[error("another synchronisation is running in this folder")]
    Busy,
    /// The caller cancelled the step.
    #[error("the synchronisation was cancelled")]
    Cancelled,
    /// A program that synchronisation needs was not found.
    #[error("git was not found; install it and put it on the PATH")]
    ProgramMissing,
    /// A git command failed.
    #[error("git {command} failed")]
    Git {
        /// The git command that failed.
        command: &'static str,
        /// What git printed, with credentials and addresses hidden.
        detail: String,
    },
    /// A file operation failed.
    #[error("{what}: {source}")]
    Io {
        /// What was being done.
        what: &'static str,
        /// The operating system error.
        source: std::io::Error,
    },
    /// A document could not be encoded or decoded.
    #[error("a document could not be encoded or decoded: {0}")]
    Document(String),
    /// The identity file is damaged, so no machine id is guessed.
    #[error("the machine identity file is damaged; remove it to issue a new machine id")]
    Identity,
    /// The hosting service could not be used.
    #[error("{what}")]
    Hosting {
        /// What failed and what to do.
        what: &'static str,
        /// What `gh` printed, with credentials and addresses hidden.
        detail: String,
    },
    /// The store failed to hand over or confirm documents.
    #[error("the store failed to hand over or confirm documents: {0}")]
    Source(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl SyncError {
    /// Whether trying again later can succeed without anyone changing something.
    ///
    /// The daemon's supervisor owns the schedule and the delay between attempts; this only tells it
    /// whether a retry is worth the delay. A refused remote, a changed published file, a newer format or damaged
    /// local state need a person.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            SyncError::Busy
                | SyncError::Offline
                | SyncError::Git { .. }
                | SyncError::Io { .. }
                | SyncError::Source(_)
        )
    }

    /// What git or `gh` printed, with credentials and addresses hidden, for a person who asks for
    /// details.
    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        match self {
            SyncError::Git { detail, .. } | SyncError::Hosting { detail, .. }
                if !detail.is_empty() =>
            {
                Some(detail.as_str())
            }
            _ => None,
        }
    }
}

/// An adapter for `map_err` that names what a file operation was doing.
pub(super) fn io(what: &'static str) -> impl FnOnce(std::io::Error) -> SyncError {
    move |source| SyncError::Io { what, source }
}
