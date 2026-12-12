//! The AMD display library (`atiadlxx.dll`): open it from the system directory, ask for the
//! adapter list and the power-management log of one adapter, and close it.
//!
//! The answers are copied into plain integers and bytes; `super` parses them.
#![allow(unsafe_code)]

use std::ffi::{c_int, c_void};

use libloading::Library;
use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library as WindowsLibrary};

use super::{ADAPTER_INFO_SIZE, MAX_SENSORS};

const ADL_OK: c_int = 0;
const LIBRARY: &str = "atiadlxx.dll";

type Allocator = unsafe extern "system" fn(c_int) -> *mut c_void;
type CreateFn = unsafe extern "system" fn(Allocator, c_int, *mut *mut c_void) -> c_int;
type DestroyFn = unsafe extern "system" fn(*mut c_void) -> c_int;
type CountFn = unsafe extern "system" fn(*mut c_void, *mut c_int) -> c_int;
type InfoFn = unsafe extern "system" fn(*mut c_void, *mut u8, c_int) -> c_int;
type PmLogFn = unsafe extern "system" fn(*mut c_void, c_int, *mut PmLogOutput) -> c_int;

/// `ADLPMLogDataOutput`: a size and one `{ supported, value }` pair per sensor.
#[repr(C)]
struct PmLogOutput {
    size: c_int,
    sensors: [[c_int; 2]; MAX_SENSORS],
}

/// The library never asks this program to allocate for it: the calls made here take buffers
/// that this program owns, so a request is refused.
unsafe extern "system" fn refuse_allocation(_size: c_int) -> *mut c_void {
    std::ptr::null_mut()
}

/// An open library and its context, released exactly once when dropped.
pub(super) struct Adl {
    destroy: DestroyFn,
    count: CountFn,
    info: InfoFn,
    pm_log: PmLogFn,
    /// Address of the context the library returned; zero is never stored.
    context: usize,
    /// Kept last so that the code behind the function pointers outlives them.
    _library: Library,
}

impl Adl {
    /// Loads the library from the system directory by its full path and creates a context.
    pub(super) fn open() -> Result<Adl, String> {
        let directory = crate::windows::system::system_directory()
            .ok_or("the Windows system directory could not be determined")?;
        let path = directory.join(LIBRARY);
        if !path.is_file() {
            return Err("the AMD driver library is not installed".into());
        }
        // SAFETY: loading runs the library's initialisation code; the file is the vendor driver
        // library in the system directory, loaded by full path and with its dependencies
        // searched only in the system directory.
        let windows =
            unsafe { WindowsLibrary::load_with_flags(&path, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .map_err(|error| format!("the AMD driver library did not load: {error}"))?;
        let library = Library::from(windows);

        let create: CreateFn = symbol(&library, b"ADL2_Main_Control_Create\0")?;
        let destroy: DestroyFn = symbol(&library, b"ADL2_Main_Control_Destroy\0")?;
        let count: CountFn = symbol(&library, b"ADL2_Adapter_NumberOfAdapters_Get\0")?;
        let info: InfoFn = symbol(&library, b"ADL2_Adapter_AdapterInfo_Get\0")?;
        let pm_log: PmLogFn = symbol(&library, b"ADL2_New_QueryPMLogData_Get\0")?;

        let mut context: *mut c_void = std::ptr::null_mut();
        // SAFETY: `create` has the signature of `ADL2_Main_Control_Create`, the allocator is a
        // valid function and `context` is a valid location for the handle it returns.
        let status = unsafe { create(refuse_allocation, 0, &raw mut context) };
        if status != ADL_OK || context.is_null() {
            return Err(format!(
                "the AMD driver library could not start (status {status})"
            ));
        }
        Ok(Adl {
            destroy,
            count,
            info,
            pm_log,
            context: context as usize,
            _library: library,
        })
    }

    /// The adapter table, `ADAPTER_INFO_SIZE` bytes per entry.
    pub(super) fn adapters(&self) -> Result<Vec<u8>, String> {
        let mut number: c_int = 0;
        // SAFETY: the context is open and `number` is a valid location to write to.
        let status = unsafe { (self.count)(self.context as *mut c_void, &raw mut number) };
        if status != ADL_OK {
            return Err(format!("the adapter count failed (status {status})"));
        }
        // The library offers at most a few hundred adapters; anything else is corrupt.
        let number = usize::try_from(number)
            .ok()
            .filter(|number| (1..=256).contains(number))
            .ok_or("the AMD driver library reported no adapter")?;
        let mut table = vec![0u8; number * ADAPTER_INFO_SIZE];
        let length = c_int::try_from(table.len()).map_err(|_| "the adapter table is too large")?;
        // SAFETY: the context is open and `table` is initialised, writable and exactly `length`
        // bytes long.
        let status =
            unsafe { (self.info)(self.context as *mut c_void, table.as_mut_ptr(), length) };
        if status != ADL_OK {
            return Err(format!("the adapter list failed (status {status})"));
        }
        Ok(table)
    }

    /// `[supported, value]` for each sensor of the adapter with this index.
    pub(super) fn sensors(&self, adapter: i32) -> Result<Vec<[i32; 2]>, String> {
        let mut output = PmLogOutput {
            size: 0,
            sensors: [[0; 2]; MAX_SENSORS],
        };
        // SAFETY: the context is open and `output` is an initialised structure of the layout
        // the library fills in.
        let status =
            unsafe { (self.pm_log)(self.context as *mut c_void, adapter, &raw mut output) };
        if status != ADL_OK {
            return Err(format!("the power log failed (status {status})"));
        }
        Ok(output.sensors.to_vec())
    }
}

impl Drop for Adl {
    fn drop(&mut self) {
        // SAFETY: the context was created by `open` and is destroyed only here; the library is
        // still loaded because its field is dropped after this body runs.
        let _status = unsafe { (self.destroy)(self.context as *mut c_void) };
    }
}

/// Looks up a function and copies its address.
fn symbol<T: Copy>(library: &Library, name: &'static [u8]) -> Result<T, String> {
    // SAFETY: the caller names the function type that matches the exported symbol; the copied
    // pointer is only used while `library` stays loaded, which `Adl` guarantees.
    let found: Result<libloading::Symbol<'_, T>, _> = unsafe { library.get(name) };
    found.map(|symbol| *symbol).map_err(|_| {
        format!(
            "the AMD driver library lacks {}",
            String::from_utf8_lossy(&name[..name.len() - 1])
        )
    })
}
