use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::model::{Metric, SeriesStats};

/// What a computer is being used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    /// A game: an executable inside a Steam or Epic library, or one a user rule names.
    Game,
    /// A build: a compiler, linker, package manager or build driver, and the processes it starts.
    Build,
    /// An application: one a user rule names, or the foreground application where the platform
    /// exposes it.
    App,
}

/// Something the computer is being used for right now. A whole process tree is one activity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Activity {
    /// What kind of use this is.
    pub kind: ActivityKind,
    /// Display name, such as a game title or a build tool.
    pub name: String,
    /// Executable name of the root process, without its directory.
    pub executable: String,
    /// Base name of the enclosing Git repository, for builds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// Resource use of every process that shares an executable name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessUsage {
    /// Executable name, without its directory.
    pub executable: String,
    /// How many processes share the executable name.
    pub processes: u32,
    /// Percentage of the whole machine, 0 to 100.
    pub cpu_percent: f64,
    /// Resident memory of all the processes together, in bytes.
    pub memory_bytes: u64,
    /// Percentage of the GPU, 0 to 100. Absent where the platform cannot attribute GPU use to a
    /// process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_percent: Option<f64>,
    /// What else the platform says about it: its swap, faults, video memory and disk traffic. Only
    /// what was read is here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<(Metric, f64)>,
}

/// How a session ended, or that it has not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOutcome {
    /// Still running.
    Open,
    /// The activity stopped on its own.
    Ended,
    /// An application crash or hang was recorded for it.
    Crashed,
    /// The machine or the service stopped while it was running.
    Interrupted,
}

/// One continuous stretch of an activity.
///
/// A session opens when the activity appears and tolerates gaps up to a grace period. When it
/// closes it stores its duration and the statistics of the metrics measured while it ran.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    /// Identifies the session across machines and restarts.
    pub id: Uuid,
    /// The activity this session belongs to.
    pub activity: Activity,
    /// When the activity first appeared.
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    /// When the session closed. Absent while it is [`SessionOutcome::Open`].
    #[serde(
        with = "time::serde::rfc3339::option",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub ended_at: Option<OffsetDateTime>,
    /// How the session ended, or that it has not.
    pub outcome: SessionOutcome,
    /// Machine metrics while it ran, plus `process.*` for the activity itself.
    pub stats: Vec<SeriesStats>,
}
