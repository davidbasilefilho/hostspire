//! Telling that the machine slept, so that a gap in the history is never mistaken for a crash.
//!
//! The service keeps running through a sleep: nothing restarts and nothing is lost, but nothing
//! is read either. A beat that runs at a steady pace, apart from any job that can fail and be
//! tried again later, notices that it was not run for much longer than its interval and the
//! history records it, so the gap has an explanation next to it.

use std::time::{Duration, Instant};

use time::OffsetDateTime;

use crate::model::{Event, EventKind, Severity};

/// Notices that the process did not run for much longer than it should have.
#[derive(Debug, Clone)]
pub struct WakeDetector {
    threshold: Duration,
    last: Option<(OffsetDateTime, Instant)>,
}

impl WakeDetector {
    /// A detector that reports a pause of at least `threshold`.
    #[must_use]
    pub fn new(threshold: Duration) -> WakeDetector {
        WakeDetector {
            threshold,
            last: None,
        }
    }

    /// Notes a beat at the wall time `wall` and the monotonic time `mono`, and returns how long
    /// the process was paused since the previous beat when that is at least the threshold.
    ///
    /// Systems differ in whether the monotonic clock runs during sleep, and a wall clock can be
    /// set back, so the longer of the two gaps counts: a pause shows in at least one of them.
    pub fn observe(&mut self, wall: OffsetDateTime, mono: Instant) -> Option<Duration> {
        let (last_wall, last_mono) = self.last.replace((wall, mono))?;
        let wall_gap = Duration::try_from(wall - last_wall).unwrap_or(Duration::ZERO);
        let mono_gap = mono.saturating_duration_since(last_mono);
        let gap = wall_gap.max(mono_gap);
        (gap >= self.threshold).then_some(gap)
    }
}

/// The event that records a pause of `gap` ending at `at`. One pause is one event: the key holds
/// the second it ended.
#[must_use]
pub fn wake_event(at: OffsetDateTime, gap: Duration) -> Event {
    let seconds = gap.as_secs();
    let length = if seconds >= 120 {
        format!("{} minutes", seconds / 60)
    } else {
        format!("{seconds} seconds")
    };
    Event {
        key: format!("wake-{}", at.unix_timestamp()),
        at,
        kind: EventKind::Marker,
        severity: Severity::Info,
        source: "hostspire".to_owned(),
        summary: format!(
            "The machine woke from sleep, or the service was suspended, after {length}; nothing was read meanwhile."
        ),
        executable: None,
        session: None,
    }
}
