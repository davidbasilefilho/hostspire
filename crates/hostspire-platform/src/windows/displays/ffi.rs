//! The display enumeration interface: attached displays with their current mode.
#![allow(unsafe_code)]

use windows_sys::Win32::Graphics::Gdi::{
    DEVMODEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS,
    EnumDisplayDevicesW, EnumDisplaySettingsW,
};

use super::RawDisplay;

/// Stops a runaway enumeration; no machine has this many displays.
const MAX_DEVICES: u32 = 64;

fn text(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// Every display attached to the desktop with its current resolution and refresh rate.
pub(super) fn attached() -> Vec<RawDisplay> {
    let mut found = Vec::new();
    for index in 0..MAX_DEVICES {
        let mut adapter = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: a null device name enumerates adapters and `adapter` is initialised with its
        // size, as the call requires.
        let more = unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &raw mut adapter, 0) };
        if more == 0 {
            break;
        }
        if adapter.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0 {
            continue;
        }
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        // SAFETY: `DeviceName` is NUL-terminated by the call above and `mode` is initialised
        // with its size.
        let ok = unsafe {
            EnumDisplaySettingsW(
                adapter.DeviceName.as_ptr(),
                ENUM_CURRENT_SETTINGS,
                &raw mut mode,
            )
        };
        if ok == 0 {
            continue;
        }
        let mut monitor = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: the adapter's device name selects its first monitor and `monitor` is
        // initialised with its size.
        let has_monitor =
            unsafe { EnumDisplayDevicesW(adapter.DeviceName.as_ptr(), 0, &raw mut monitor, 0) };
        found.push(RawDisplay {
            name: (has_monitor != 0).then(|| text(&monitor.DeviceString)),
            width: mode.dmPelsWidth,
            height: mode.dmPelsHeight,
            frequency: mode.dmDisplayFrequency,
        });
    }
    found
}
