//! The system directory, the foreground process, the handle count and the battery.

mod ffi;

use std::path::PathBuf;

/// Raw battery fields of `GetSystemPowerStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PowerStatus {
    /// 0 offline, 1 online, 255 unknown.
    pub ac_line: u8,
    /// Bit flags; 128 means that there is no system battery and 255 that it is unknown.
    pub battery_flag: u8,
    /// 0 to 100, or 255 when unknown.
    pub battery_percent: u8,
}

/// The Windows system directory, from which vendor libraries are loaded.
pub(crate) fn system_directory() -> Option<PathBuf> {
    ffi::system_directory()
}

/// Process that owns the foreground window.
pub(crate) fn foreground_pid() -> Option<u32> {
    ffi::foreground_pid()
}

/// Number of handles this process holds open.
pub(crate) fn open_handle_count() -> Option<usize> {
    ffi::open_handle_count().map(|count| count as usize)
}

/// Battery and mains state.
pub(crate) fn power_status() -> Option<PowerStatus> {
    ffi::power_status()
}
