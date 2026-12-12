//! Stability events from the logs the system keeps: hardware errors, crashes, resets, memory
//! exhaustion and disk errors.
//!
//! Each system has its own log; this module returns the same plain events from all of them.

use time::OffsetDateTime;

use crate::os;
use crate::types::Diagnostic;

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventClass {
    /// The machine went down without shutting down cleanly.
    UncleanShutdown,
    /// A bug check, kernel oops or kernel panic.
    SystemCrash,
    /// A hardware error reported by the platform, such as a machine check.
    HardwareError,
    /// The graphics driver reset the GPU or recovered from a hang.
    GpuReset,
    /// An I/O or file system error on a disk.
    DiskError,
    /// The system ran out of memory or killed a process for it.
    OutOfMemory,
    /// An application crashed.
    AppCrash,
    /// An application stopped responding.
    AppHang,
}

/// How serious an event is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Worth knowing.
    Info,
    /// Something went wrong and recovered.
    Warning,
    /// Something went wrong.
    Error,
    /// The machine or a whole program went down.
    Critical,
}

/// One entry of a system log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEvent {
    /// Identifies the entry in its log and stays the same each time the log is read.
    pub id: String,
    /// When it happened.
    pub at: OffsetDateTime,
    /// What kind of event it is.
    pub class: EventClass,
    /// How serious it is.
    pub level: Level,
    /// Which log and provider it came from, such as `System/Microsoft-Windows-Kernel-Power 41`.
    pub source: String,
    /// One line describing it. It may still contain paths, user names or addresses that the
    /// caller must remove before storing it.
    pub detail: String,
    /// File name of the application involved, for crashes and hangs.
    pub executable: Option<String>,
}

/// Events read from the system logs, and why some could not be read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventRead {
    /// Events at or after the requested time, oldest first.
    pub events: Vec<RawEvent>,
    /// Logs that could not be read, and why.
    pub diagnostics: Vec<Diagnostic>,
}

/// Reads the events that happened at or after `since`, oldest first, at most `limit` per log.
///
/// An event that was already read is returned again if it is not older than `since`: the caller
/// removes repeats by [`RawEvent::id`]. A log that cannot be read is explained in the result and
/// does not stop the others.
#[must_use]
pub fn read_events(since: OffsetDateTime, limit: usize) -> EventRead {
    os::events(since, limit.max(1))
}
