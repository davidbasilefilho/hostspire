use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

/// What an [`Event`] records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// The machine went down without a clean shutdown, as opposed to the service being killed.
    UncleanShutdown,
    /// The operating system crashed: a bug check, kernel panic or kernel oops.
    SystemCrash,
    /// A hardware error reported by the platform, such as a machine check or a WHEA record.
    HardwareError,
    /// The graphics driver or the GPU was reset.
    GpuReset,
    /// A disk or file system reported an I/O error.
    DiskError,
    /// The system ran out of memory and ended a process.
    OutOfMemory,
    /// An application crashed.
    AppCrash,
    /// An application stopped responding.
    AppHang,
    /// Hardware, firmware, driver or system version changed.
    Change,
    /// Written by the person with `hostspire mark`.
    Marker,
}

/// How serious an [`Event`] is. Variants are ordered from least to most serious.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Worth knowing, not a problem: a change or a marker.
    Info,
    /// Something unusual that did not interrupt the person's work.
    Warning,
    /// Something failed.
    Error,
    /// The machine or an application went down.
    Critical,
}

/// Something that happened on the machine and is worth tying to a performance or stability change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Stable across repeated reads of the same log entry, so storing it twice is harmless.
    pub key: String,
    /// When it happened.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// What it records.
    pub kind: EventKind,
    /// How serious it is.
    pub severity: Severity,
    /// Where it came from, such as a Windows event provider and id.
    pub source: String,
    /// One line without personal paths or user names.
    pub summary: String,
    /// Executable name of the application involved, without its directory, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    /// The session the event ended, such as the one an application crash belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<Uuid>,
}
