//! Small Windows calls that return a number or a short string: the system directory, the
//! foreground process, the handle count and the power status.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::PowerStatus;

/// The Windows system directory, such as `C:\Windows\System32`.
pub(super) fn system_directory() -> Option<PathBuf> {
    const CAPACITY: usize = 260;
    let mut buffer = [0u16; CAPACITY];
    // SAFETY: `buffer` is valid for `CAPACITY` writes and the length passed is `CAPACITY`.
    let written = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), CAPACITY as u32) } as usize;
    // Zero is a failure and a value of `CAPACITY` or more means the path did not fit.
    if written == 0 || written >= CAPACITY {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&buffer[..written])))
}

/// Process that owns the foreground window; `None` when no window has the focus.
pub(super) fn foreground_pid() -> Option<u32> {
    // SAFETY: the call takes no arguments and returns a window handle or null.
    let window: HWND = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: `window` came from the call above and `pid` is a valid location to write to.
    let thread = unsafe { GetWindowThreadProcessId(window, &raw mut pid) };
    (thread != 0 && pid != 0).then_some(pid)
}

/// Number of handles this process holds open.
pub(super) fn open_handle_count() -> Option<u32> {
    let mut count = 0u32;
    // SAFETY: `GetCurrentProcess` takes no arguments and returns a pseudo handle.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is the pseudo handle of this process and `count` is a valid location to
    // write to.
    let ok = unsafe { GetProcessHandleCount(process, &raw mut count) };
    (ok != 0).then_some(count)
}

/// Battery and mains state of the machine.
pub(super) fn power_status() -> Option<PowerStatus> {
    let mut status = SYSTEM_POWER_STATUS {
        ACLineStatus: 0,
        BatteryFlag: 0,
        BatteryLifePercent: 0,
        SystemStatusFlag: 0,
        BatteryLifeTime: 0,
        BatteryFullLifeTime: 0,
    };
    // SAFETY: `status` is a valid, initialised structure that the call fills in.
    let ok = unsafe { GetSystemPowerStatus(&raw mut status) };
    (ok != 0).then_some(PowerStatus {
        ac_line: status.ACLineStatus,
        battery_flag: status.BatteryFlag,
        battery_percent: status.BatteryLifePercent,
    })
}
