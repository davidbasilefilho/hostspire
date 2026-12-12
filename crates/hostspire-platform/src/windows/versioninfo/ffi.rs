//! The version resource interface: copy the version block of an executable.
#![allow(unsafe_code)]

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW};

/// Upper bound on a version block; real ones are a few kilobytes.
const MAX_BYTES: u32 = 1024 * 1024;

/// The raw version block of the file, or `None` when it has none.
pub(super) fn block(path: &Path) -> Option<Vec<u8>> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call; the handle output may be null.
    let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), std::ptr::null_mut()) };
    if size == 0 || size > MAX_BYTES {
        return None;
    }
    let mut buffer = vec![0u8; size as usize];
    // SAFETY: `wide` is NUL-terminated and `buffer` is initialised, writable and `size` bytes long.
    let ok = unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, size, buffer.as_mut_ptr().cast()) };
    (ok != 0).then_some(buffer)
}
