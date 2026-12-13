//! Frames per second of the application drawing in exclusive full screen, from the AMD driver.
//!
//! The driver offers no frame rate for windowed or borderless applications (vendor header
//! `IPerformanceMonitoring.h`), so even while this source works it usually has no reading. The
//! driver samples only while tracking is on, and that leaks handles inside the vendor library, so
//! tracking is off until the caller asks for it with [`crate::Sampler::set_fps_tracking`]; the
//! collector of hostspire does while a game that has a session open is in the foreground, and at
//! most once every ten seconds, because the library leaks handles at each change.

mod ffi;

use std::sync::Mutex;

use ffi::Adlx;

use crate::source::{Context, Source};
use crate::types::{Observation, Quantity, SourceStatus};

const NAME: &str = "amd.adlx";
const PROVIDES: &[Quantity] = &[Quantity::Fps];

/// Accepts what a display can plausibly run at; anything else is a glitch, not a reading.
pub(crate) fn plausible(fps: i32) -> Option<f64> {
    (1..=2_000).contains(&fps).then(|| f64::from(fps))
}

/// ADLX as a source of readings.
pub(crate) struct FpsSource {
    state: Result<&'static Mutex<Adlx>, String>,
    tracking: bool,
}

impl FpsSource {
    /// Opens the library; a machine without it gets a source that says why.
    pub(crate) fn new() -> FpsSource {
        FpsSource {
            state: ffi::shared().as_ref().map_err(Clone::clone),
            tracking: false,
        }
    }
}

impl Source for FpsSource {
    fn set_fps_tracking(&mut self, on: bool) {
        if let Ok(shared) = &self.state
            && let Ok(mut adlx) = shared.lock()
        {
            self.tracking = adlx.set_tracking(on).is_ok() && on;
        }
    }

    fn read(&mut self, context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let shared = match &self.state {
            Ok(shared) => shared,
            Err(reason) => return SourceStatus::unavailable(NAME, PROVIDES, reason.clone()),
        };
        if !self.tracking {
            return SourceStatus::unavailable(
                NAME,
                PROVIDES,
                "frame rate tracking is turned on while a game that has a session open is in the foreground, and off now",
            );
        }
        let Ok(adlx) = shared.lock() else {
            return SourceStatus::unavailable(
                NAME,
                PROVIDES,
                "the AMD ADLX library is unusable after an earlier failure",
            );
        };
        match adlx.frames_per_second() {
            Ok(fps) => {
                // The driver reports the frame rate of the system, not of one adapter; it is
                // tied to the only GPU when there is one.
                let label = context.gpus.only();
                out.extend(
                    fps.and_then(plausible)
                        .and_then(|fps| Observation::new(Quantity::Fps, label, fps)),
                );
                SourceStatus::working(NAME, PROVIDES)
            }
            Err(reason) => SourceStatus::unavailable(NAME, PROVIDES, reason),
        }
    }
}
