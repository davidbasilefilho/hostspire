//! Frames per second of the application that is drawing, from the AMD driver.
//!
//! The vendor header (`IPerformanceMonitoring.h`) describes the frame rate for applications in
//! exclusive full screen, yet the driver was measured to report a plausible one for a game in a
//! borderless window too. Which applications it follows is the driver's own business, so a tick
//! without a reading is normal, and nothing here assumes a display mode.
//!
//! The driver samples only while tracking is on, and the vendor library leaks about four handles a
//! second while it does. A process cannot take them back, so this library is never loaded in the
//! service: it is loaded in a helper process that the service starts while a game that has a
//! session open is in the foreground, and replaces every ten minutes, which frees what the old one
//! leaked (see `crate::fps`). This module is the reading side of that helper.

mod ffi;

use ffi::Adlx;

use crate::fps::FrameRate;

/// Whether the library that gives the frame rate is on this machine, which the service asks before
/// it starts a helper that could not work.
pub(crate) fn installed() -> Result<(), String> {
    ffi::library_path().map(|_| ())
}

/// The frame rate, read from the library with tracking on.
struct Reader {
    adlx: Adlx,
}

impl FrameRate for Reader {
    fn read(&mut self) -> Result<Option<i32>, String> {
        self.adlx.frames_per_second()
    }
}

/// Loads the library and turns tracking on, until the reader is dropped.
pub(crate) fn reader() -> Result<Box<dyn FrameRate>, String> {
    let mut adlx = Adlx::open()?;
    adlx.set_tracking(true)?;
    Ok(Box::new(Reader { adlx }))
}
