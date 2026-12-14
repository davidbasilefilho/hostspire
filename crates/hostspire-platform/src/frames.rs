//! The frame rate, from a count of frames that only grows.
//!
//! Windows counts the frames that each display is given, whichever program drew them and whichever
//! driver shows them. Two counts of the same display and the time between them give the frames each
//! second, averaged over the whole tick, so that no moment is left out. Reading the counts is the
//! business of the system's own module.

use std::time::{Duration, Instant};

/// The longest time between two counts that one frame rate can stand for. A machine that slept, or
/// was too busy to be read, has no frame rate for that time. The sessions count no time of a tick
/// longer than this either.
const LONGEST: Duration = Duration::from_secs(30);

/// The most frames a second that a display is taken to be given. More than this is a count that
/// started again or a glitch, not a reading.
const MOST: f64 = 2_000.0;

/// The last count and what it belongs to.
#[derive(Debug)]
struct Counted<D> {
    display: D,
    frames: u32,
    at: Instant,
}

/// Turns the counts of a display into frames a second.
#[derive(Debug)]
pub(crate) struct FrameRate<D> {
    last: Option<Counted<D>>,
}

impl<D: PartialEq> FrameRate<D> {
    pub(crate) fn new() -> FrameRate<D> {
        FrameRate { last: None }
    }

    /// Takes the count of `display` at `at` and gives the frames a second since the count before.
    /// There is none for the first count, for another display than before, after a pause, and when
    /// the count went back, as it does when the graphics driver starts again.
    pub(crate) fn take(&mut self, display: D, frames: u32, at: Instant) -> Option<f64> {
        let last = self.last.replace(Counted {
            display,
            frames,
            at,
        })?;
        let now = self.last.as_ref()?;
        if now.display != last.display {
            return None;
        }
        let elapsed = at.saturating_duration_since(last.at);
        if elapsed.is_zero() || elapsed > LONGEST {
            return None;
        }
        let shown = frames.checked_sub(last.frames)?;
        Some(f64::from(shown) / elapsed.as_secs_f64()).filter(|rate| *rate <= MOST)
    }

    /// Forgets the last count, when no display could be read.
    pub(crate) fn forget(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: a rate made of two counts that do not belong together (another display, a
    // count that started again, the time the machine slept), which is an impossible number in the
    // history of a game; or a game that froze left out instead of counted as no frames.
    #[test]
    fn only_two_counts_of_one_display_close_in_time_make_a_frame_rate() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut rate = FrameRate::new();

        assert_eq!(rate.take("one", 1_000, at(0)), None, "the first count");
        assert_eq!(rate.take("one", 1_340, at(2)), Some(170.0));
        assert_eq!(rate.take("one", 1_340, at(4)), Some(0.0), "it froze");
        assert_eq!(rate.take("two", 9_000, at(6)), None, "another display");
        assert_eq!(rate.take("two", 9_120, at(8)), Some(60.0));
        assert_eq!(rate.take("two", 10, at(10)), None, "it started again");
        assert_eq!(rate.take("two", 130, at(12)), Some(60.0));
        assert_eq!(rate.take("two", 400, at(3_600)), None, "the machine slept");
        assert_eq!(rate.take("two", 90_000, at(3_602)), None, "a glitch");
        rate.forget();
        assert_eq!(rate.take("two", 90_120, at(3_604)), None);
    }
}
