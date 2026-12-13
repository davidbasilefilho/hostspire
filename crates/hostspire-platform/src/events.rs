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
    /// Set when a log holds more than was returned: every log was read completely up to this
    /// moment, and the next reading goes on from here. Events after it can be in the result, and
    /// more of them can be missing from it. `None` when every log was read to its end.
    pub complete_until: Option<OffsetDateTime>,
}

impl EventRead {
    /// Notes that one of the logs was read only up to `at`.
    pub(crate) fn cut_at(&mut self, at: OffsetDateTime) {
        self.complete_until = Some(self.complete_until.map_or(at, |end| end.min(at)));
    }

    /// Puts the events in order, without repeats, and keeps the `limit` oldest. The newest are
    /// the ones to leave for the next reading: dropping the oldest would lose them, because
    /// reading goes on from the last event that was kept.
    #[cfg(any(target_os = "linux", target_os = "macos", test))]
    pub(crate) fn keep_oldest(&mut self, limit: usize) {
        self.events.sort_by_key(|event| event.at);
        self.events.dedup_by(|a, b| a.id == b.id);
        if self.events.len() > limit {
            self.events.truncate(limit);
            if let Some(last) = self.events.last().map(|event| event.at) {
                self.cut_at(last);
            }
        }
    }
}

/// Reads the events that happened at or after `since`, oldest first, at most `limit` per log. When a
/// log holds more, its oldest are returned and [`EventRead::complete_until`] says where to go on.
///
/// An event that was already read is returned again if it is not older than `since`: the caller
/// removes repeats by [`RawEvent::id`]. A log that cannot be read is explained in the result and
/// does not stop the others.
#[must_use]
pub fn read_events(since: OffsetDateTime, limit: usize) -> EventRead {
    os::events(since, limit.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str, second: i64) -> RawEvent {
        RawEvent {
            id: id.to_owned(),
            at: OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(second),
            class: EventClass::DiskError,
            level: Level::Error,
            source: "log".to_owned(),
            detail: String::new(),
            executable: None,
        }
    }

    // Mistake caught: a long log losing its oldest events, because the newest were kept and reading
    // goes on after them.
    #[test]
    fn a_log_longer_than_the_limit_gives_its_oldest_and_says_where_it_stopped() {
        let mut read = EventRead {
            events: vec![event("c", 3), event("a", 1), event("b", 2), event("a", 1)],
            ..EventRead::default()
        };
        read.keep_oldest(3);
        assert_eq!(read.complete_until, None, "the repeat does not count");
        read.keep_oldest(2);
        let ids: Vec<&str> = read.events.iter().map(|event| event.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(read.complete_until, Some(event("b", 2).at));
        // Another log that stopped earlier decides.
        read.cut_at(event("x", 1).at);
        read.cut_at(event("x", 5).at);
        assert_eq!(read.complete_until, Some(event("x", 1).at));
    }
}
