//! The two calls behind the process list. Neither reads the memory of another process, injects
//! anything or installs a hook.
//!
//! * One system-wide query, `NtQuerySystemInformation(SystemProcessInformation)`, that opens no
//!   process. Microsoft recommends reaching it through run-time linking so that a system
//!   without it can be reported, which is what loading it by name does here.
//! * The image path of one process, with the one access right that reads no memory,
//!   `PROCESS_QUERY_LIMITED_INFORMATION`.
//!
//! The answer of the query is parsed by `crate::winproc`.
#![allow(unsafe_code)]

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use libloading::Library;
use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library as WindowsLibrary};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

use crate::winproc::{RawProcess, parse_processes};

/// `SystemProcessInformation` of `SYSTEM_INFORMATION_CLASS`.
const SYSTEM_PROCESS_INFORMATION: i32 = 5;
/// `STATUS_INFO_LENGTH_MISMATCH`: the buffer was too small and the call says how large it must be.
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
/// A first guess that fits most machines; the call reports the size when it does not.
const FIRST_BYTES: usize = 1 << 20;
/// More than any machine needs; a larger answer is refused instead of allocated.
const MAX_BYTES: usize = 256 << 20;
/// Attempts when the list grows between the size query and the read.
const ATTEMPTS: usize = 6;
/// Longest path the system allows to be returned, in UTF-16 units.
const PATH_UNITS: usize = 32_768;

type NtQuerySystemInformation = unsafe extern "system" fn(
    class: i32,
    buffer: *mut c_void,
    length: u32,
    returned: *mut u32,
) -> i32;

/// The loaded query function and the buffer it fills, reused from one tick to the next.
pub(super) struct ProcessQuery {
    function: NtQuerySystemInformation,
    /// Eight-byte words keep the buffer aligned for the structures the system writes.
    buffer: Vec<u64>,
    /// Kept last so that the code behind `function` outlives it.
    _library: Library,
}

impl ProcessQuery {
    /// Loads `ntdll.dll` from the system directory and finds the query.
    pub(super) fn open() -> Result<ProcessQuery, String> {
        if !cfg!(target_pointer_width = "64") {
            return Err("only the 64-bit process list layout is known".to_owned());
        }
        let directory = crate::windows::system::system_directory()
            .ok_or("the Windows system directory could not be determined")?;
        // SAFETY: ntdll is part of every process; loading it again by its full path in the
        // system directory runs no code of ours.
        let windows = unsafe {
            WindowsLibrary::load_with_flags(
                directory.join("ntdll.dll"),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        }
        .map_err(|error| format!("ntdll did not load: {error}"))?;
        let library = Library::from(windows);
        // SAFETY: `NtQuerySystemInformation` has the signature of `NtQuerySystemInformation`
        // above, which is the documented one; the pointer is used only while `library` is loaded,
        // which `ProcessQuery` guarantees.
        let found: Result<libloading::Symbol<'_, NtQuerySystemInformation>, _> =
            unsafe { library.get(b"NtQuerySystemInformation\0") };
        let function = found
            .map(|symbol| *symbol)
            .map_err(|_| "this Windows has no NtQuerySystemInformation".to_owned())?;
        Ok(ProcessQuery {
            function,
            buffer: vec![0u64; FIRST_BYTES / 8],
            _library: library,
        })
    }

    /// Every process of the system, from one query.
    pub(super) fn snapshot(&mut self) -> Result<Vec<RawProcess>, String> {
        for _ in 0..ATTEMPTS {
            let capacity = u32::try_from(self.buffer.len() * 8)
                .map_err(|_| "the process list is too large".to_owned())?;
            let mut needed = 0u32;
            // SAFETY: `function` has the signature of `NtQuerySystemInformation`; the buffer is
            // initialised, writable, aligned for the structures and `capacity` bytes long, and
            // `needed` is a valid location to write to.
            let status = unsafe {
                (self.function)(
                    SYSTEM_PROCESS_INFORMATION,
                    self.buffer.as_mut_ptr().cast::<c_void>(),
                    capacity,
                    &raw mut needed,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                // The list may grow before the next call, so leave room for new processes.
                let wanted = (needed as usize).saturating_add(64 * 1024);
                if wanted > MAX_BYTES {
                    return Err("the process list is implausibly large".to_owned());
                }
                self.buffer = vec![0u64; wanted.div_ceil(8)];
                continue;
            }
            if status < 0 {
                return Err(format!(
                    "the process list could not be read (status {:#x})",
                    status as u32
                ));
            }
            let base = self.buffer.as_ptr() as u64;
            let written = (needed as usize).min(self.buffer.len() * 8);
            // SAFETY: the buffer is initialised memory of `self.buffer.len() * 8` bytes and
            // `written` does not exceed it; it is not modified while the slice lives.
            let bytes =
                unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), written) };
            return Ok(parse_processes(bytes, base));
        }
        Err("the process list kept growing while it was read".to_owned())
    }
}

/// The path of the image of a process, read with the limited query right only. `None` when the
/// system refuses, which it does for protected processes, or when the process has ended.
pub(super) fn image_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: the call takes plain values; the handle it returns is closed below.
    let handle: HANDLE = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buffer = vec![0u16; PATH_UNITS];
    let mut size = PATH_UNITS as u32;
    // SAFETY: `handle` is open, `buffer` is writable for `size` units and `size` is a valid
    // location that receives the number of units written, without the terminator.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &raw mut size,
        )
    };
    // SAFETY: `handle` was returned by `OpenProcess` above and is closed exactly once.
    let _closed = unsafe { CloseHandle(handle) };
    if ok == 0 {
        return None;
    }
    let written = (size as usize).min(buffer.len());
    Some(PathBuf::from(OsString::from_wide(&buffer[..written])))
}
