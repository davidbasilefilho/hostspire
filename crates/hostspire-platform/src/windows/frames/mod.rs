//! Frames a second on the display of the window in front, as the graphics kernel of Windows counts
//! them.
//!
//! The count belongs to a display, not to a program, and it is given to any program without
//! elevation: no process is opened, no driver library is loaded and nothing runs beside the service.
//! A game in front that fills its display is all that the display shows, so the count is the game's,
//! frames that the game or the driver generated included. Behind another window it is not, which is
//! why the caller keeps the reading only while a game is in front.
//!
//! The interface (`D3DKMTQueryStatistics`) is in the public headers of the Windows driver kit and has
//! no page of its own. It was compared with the frame rate of a vendor's driver over 44 minutes of a
//! game: both agreed while the driver gave one, and the count never failed.

mod ffi;

use std::time::Instant;

use ffi::{Display, DisplayName};

use crate::frames::FrameRate;
use crate::source::{Context, Source};
use crate::types::{Observation, Quantity, SourceStatus};

const NAME: &str = "windows.frames";
const PROVIDES: &[Quantity] = &[Quantity::Fps];

/// The frame rate of the display that shows the window in front.
pub(super) struct FrameSource {
    /// The display that was found last, with its name, so that it is looked up only when the window
    /// in front moves to another one.
    found: Option<(DisplayName, Display)>,
    rate: FrameRate<Display>,
}

impl FrameSource {
    pub(super) fn new() -> FrameSource {
        FrameSource {
            found: None,
            rate: FrameRate::new(),
        }
    }

    /// The frames that the display of the window in front was given so far, or `None` when no
    /// window is in front.
    fn count(&mut self) -> Result<Option<(Display, u32)>, String> {
        let Some(name) = ffi::foreground_display() else {
            return Ok(None);
        };
        let display = match &self.found {
            Some((known, display)) if *known == name => *display,
            _ => {
                let display = ffi::display(&name)?;
                self.found = Some((name, display));
                display
            }
        };
        Ok(Some((display, ffi::frames(display)?)))
    }
}

impl Source for FrameSource {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        match self.count() {
            Ok(Some((display, frames))) => {
                if let Some(rate) = self.rate.take(display, frames, Instant::now()) {
                    out.extend(Observation::new(Quantity::Fps, None, rate));
                }
                SourceStatus::working(NAME, PROVIDES)
            }
            Ok(None) => {
                self.rate.forget();
                SourceStatus::working(NAME, PROVIDES)
            }
            Err(reason) => {
                // A display that was turned off or a driver that started again is looked up anew.
                self.found = None;
                self.rate.forget();
                SourceStatus::unavailable(NAME, PROVIDES, reason)
            }
        }
    }
}
