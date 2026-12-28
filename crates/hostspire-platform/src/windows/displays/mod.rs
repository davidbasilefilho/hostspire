//! Attached displays: resolution and refresh rate.

mod ffi;

/// A display as the system reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawDisplay {
    /// The monitor's driver-given name, such as `Generic PnP Monitor`.
    pub name: Option<String>,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Refresh rate in hertz; 0 and 1 mean the hardware default.
    pub frequency: u32,
}

/// Attached displays.
pub(crate) fn attached() -> Vec<RawDisplay> {
    ffi::attached()
}
