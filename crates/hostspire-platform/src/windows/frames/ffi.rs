//! The display that shows the window in front, and how many frames Windows has given it.
#![allow(unsafe_code)]

use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME, D3DKMT_QUERYSTATISTICS,
    D3DKMT_QUERYSTATISTICS_0, D3DKMT_QUERYSTATISTICS_QUERY_VIDPNSOURCE,
    D3DKMT_QUERYSTATISTICS_VIDPNSOURCE, D3DKMTCloseAdapter, D3DKMTOpenAdapterFromGdiDisplayName,
    D3DKMTQueryStatistics,
};
use windows_sys::Win32::Foundation::LUID;
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// The name that Windows gives a display, such as `\\.\DISPLAY1`, ended by a zero.
pub(super) type DisplayName = [u16; 32];

/// One output of one graphics adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Display {
    /// The two halves of the adapter's identifier, which is new after each start of Windows.
    adapter: (u32, i32),
    output: u32,
}

/// The display that shows most of the window in front; `None` when no window is in front.
pub(super) fn foreground_display() -> Option<DisplayName> {
    // SAFETY: the call takes no arguments and returns a window handle or null.
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return None;
    }
    // SAFETY: the call takes any window handle, and one whose window is gone by now only changes
    // which display it answers.
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `info` is initialised and says its own size, which tells the call that the structure
    // is the longer one, with the name of the display.
    let ok = unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()) };
    (ok != 0).then_some(info.szDevice)
}

/// The output that `name` stands for.
pub(super) fn display(name: &DisplayName) -> Result<Display, String> {
    let mut opened = D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME {
        DeviceName: *name,
        ..Default::default()
    };
    // SAFETY: `opened` is initialised, and its name came from the system and ends with a zero.
    let status = unsafe { D3DKMTOpenAdapterFromGdiDisplayName(&raw mut opened) };
    if status != 0 {
        return Err(format!(
            "Windows gives no frame count for this display ({status:#x})"
        ));
    }
    let close = D3DKMT_CLOSEADAPTER {
        hAdapter: opened.hAdapter,
    };
    // SAFETY: the adapter was opened by the call above and is closed exactly once, here.
    let _status = unsafe { D3DKMTCloseAdapter(&raw const close) };
    Ok(Display {
        adapter: (opened.AdapterLuid.LowPart, opened.AdapterLuid.HighPart),
        output: opened.VidPnSourceId,
    })
}

/// How many frames `display` was given since its adapter started.
pub(super) fn frames(display: Display) -> Result<u32, String> {
    let mut query = D3DKMT_QUERYSTATISTICS {
        Type: D3DKMT_QUERYSTATISTICS_VIDPNSOURCE,
        AdapterLuid: LUID {
            LowPart: display.adapter.0,
            HighPart: display.adapter.1,
        },
        Anonymous: D3DKMT_QUERYSTATISTICS_0 {
            QueryVidPnSource: D3DKMT_QUERYSTATISTICS_QUERY_VIDPNSOURCE {
                VidPnSourceId: display.output,
            },
        },
        ..Default::default()
    };
    // SAFETY: `query` is initialised and names one output; the call writes its answer into it, so
    // the pointer comes from a mutable place although the declaration takes a constant one.
    let status = unsafe { D3DKMTQueryStatistics((&raw mut query).cast_const()) };
    if status != 0 {
        return Err(format!(
            "Windows did not give the frame count of the display ({status:#x})"
        ));
    }
    // SAFETY: the call succeeded for an output, which fills this member of the answer; all of its
    // fields are plain numbers and the whole structure was initialised.
    let answer = unsafe { query.QueryResult.VidPnSourceInformation };
    Ok(answer.GlobalInformation.Frame)
}
