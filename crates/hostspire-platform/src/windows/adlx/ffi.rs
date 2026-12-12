//! The AMD ADLX library (`amdadlx64.dll`, MIT licensed): ask the driver for the frame rate of
//! the application that is drawing in exclusive full screen.
//!
//! The library exposes C vtables. Only the methods used here are typed; the rest of each table
//! is placeholders that keep the offsets right, as laid out in the vendor's headers
//! (`ISystem.h` and `IPerformanceMonitoring.h`).
#![allow(unsafe_code)]

use std::ffi::{c_int, c_long, c_void};
use std::sync::{Mutex, OnceLock};

use libloading::Library;
use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library as WindowsLibrary};

const LIBRARY: &str = "amdadlx64.dll";
/// Version 2.0.0.125 of the interface, as `major << 48 | minor << 32 | release << 16 | build`.
const VERSION: u64 = (2 << 48) | 125;
/// `ADLX_OK`, `ADLX_ALREADY_ENABLED` and `ADLX_ALREADY_INITIALIZED`.
const SUCCEEDED: std::ops::RangeInclusive<c_int> = 0..=2;

type InitializeFn = unsafe extern "C" fn(u64, *mut *mut System) -> c_int;
type TerminateFn = unsafe extern "C" fn() -> c_int;

#[repr(C)]
struct System {
    vtable: *const SystemVtable,
}

/// `IADLXSystem` has no reference counting: `GetPerformanceMonitoringServices` is its tenth
/// method.
#[repr(C)]
#[derive(Clone, Copy)]
struct SystemVtable {
    before: [*const c_void; 9],
    performance_monitoring_services:
        unsafe extern "system" fn(*mut System, *mut *mut Services) -> c_int,
}

#[repr(C)]
struct Services {
    vtable: *const ServicesVtable,
}

/// `IADLXPerformanceMonitoringServices`: `Acquire`, `Release` and `QueryInterface`, eight
/// methods about sampling and history, then tracking and the metrics.
#[repr(C)]
#[derive(Clone, Copy)]
struct ServicesVtable {
    acquire: *const c_void,
    release: unsafe extern "system" fn(*mut Services) -> c_long,
    query_interface: *const c_void,
    sampling_and_history: [*const c_void; 8],
    start_tracking: unsafe extern "system" fn(*mut Services) -> c_int,
    stop_tracking: unsafe extern "system" fn(*mut Services) -> c_int,
    metrics: [*const c_void; 7],
    current_fps: unsafe extern "system" fn(*mut Services, *mut *mut Fps) -> c_int,
}

#[repr(C)]
struct Fps {
    vtable: *const FpsVtable,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FpsVtable {
    acquire: *const c_void,
    release: unsafe extern "system" fn(*mut Fps) -> c_long,
    query_interface: *const c_void,
    time_stamp: *const c_void,
    fps: unsafe extern "system" fn(*mut Fps, *mut c_int) -> c_int,
}

/// The methods of the services interface that are called, copied out of its table so that every
/// call is one unsafe operation.
#[derive(Clone, Copy)]
struct ServicesMethods {
    release: unsafe extern "system" fn(*mut Services) -> c_long,
    start_tracking: unsafe extern "system" fn(*mut Services) -> c_int,
    stop_tracking: unsafe extern "system" fn(*mut Services) -> c_int,
    current_fps: unsafe extern "system" fn(*mut Services, *mut *mut Fps) -> c_int,
}

/// An initialised library with its performance monitoring services, released exactly once.
pub(super) struct Adlx {
    terminate: TerminateFn,
    /// Address of the services interface; zero until it is obtained.
    services: usize,
    methods: Option<ServicesMethods>,
    /// Whether the library samples performance metrics. It leaks handles while it does.
    tracking: bool,
    /// Kept last so that the code behind the function pointers outlives them.
    _library: Library,
}

impl Adlx {
    /// Loads the library from the system directory by its full path and obtains the services.
    pub(super) fn open() -> Result<Adlx, String> {
        let directory = crate::windows::system::system_directory()
            .ok_or("the Windows system directory could not be determined")?;
        let path = directory.join(LIBRARY);
        if !path.is_file() {
            return Err("the AMD ADLX library is not installed".into());
        }
        // SAFETY: loading runs the library's initialisation code; the file is the vendor driver
        // library in the system directory, loaded by full path and with its dependencies
        // searched only in the system directory.
        let windows =
            unsafe { WindowsLibrary::load_with_flags(&path, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .map_err(|error| format!("the AMD ADLX library did not load: {error}"))?;
        let library = Library::from(windows);
        let initialize: InitializeFn = symbol(&library, b"ADLXInitialize\0")?;
        let terminate: TerminateFn = symbol(&library, b"ADLXTerminate\0")?;

        let mut system: *mut System = std::ptr::null_mut();
        // SAFETY: `initialize` has the signature of `ADLXInitialize` and `system` is a valid
        // location for the interface pointer it returns.
        let status = unsafe { initialize(VERSION, &raw mut system) };
        if !SUCCEEDED.contains(&status) || system.is_null() {
            return Err(format!(
                "the AMD ADLX library did not start (status {status})"
            ));
        }
        // From here on dropping `adlx` terminates the library, including on an early return.
        let mut adlx = Adlx {
            terminate,
            services: 0,
            methods: None,
            tracking: false,
            _library: library,
        };
        // SAFETY: `system` came from `ADLXInitialize`; its first field is the method table.
        let table = unsafe { (*system).vtable };
        // SAFETY: the table has the layout of `SystemVtable` and holds only plain data.
        let get_services = unsafe { table.read() }.performance_monitoring_services;
        let mut services: *mut Services = std::ptr::null_mut();
        // SAFETY: `get_services` belongs to `system`, which is live, and `services` is a valid
        // location for the interface pointer.
        let status = unsafe { get_services(system, &raw mut services) };
        if !SUCCEEDED.contains(&status) || services.is_null() {
            return Err(format!(
                "the AMD performance monitoring services are not available (status {status})"
            ));
        }
        adlx.services = services as usize;
        // SAFETY: `services` is a live interface; its first field is the method table.
        let table = unsafe { (*services).vtable };
        // SAFETY: the table has the layout of `ServicesVtable` and holds only plain data.
        let table = unsafe { table.read() };
        adlx.methods = Some(ServicesMethods {
            release: table.release,
            start_tracking: table.start_tracking,
            stop_tracking: table.stop_tracking,
            current_fps: table.current_fps,
        });
        Ok(adlx)
    }

    /// Starts or stops the library's sampling of performance metrics. Frame rates exist only
    /// while it samples, and every second of sampling leaks about three handles inside the vendor
    /// library (measured), so it runs only when asked.
    pub(super) fn set_tracking(&mut self, on: bool) -> Result<(), String> {
        let Some(methods) = self.methods else {
            return Ok(());
        };
        if self.tracking == on {
            return Ok(());
        }
        let services = self.services as *mut Services;
        let status = if on {
            // SAFETY: `services` is live until `drop` and the function is its own method.
            unsafe { (methods.start_tracking)(services) }
        } else {
            // SAFETY: as above.
            unsafe { (methods.stop_tracking)(services) }
        };
        if SUCCEEDED.contains(&status) {
            self.tracking = on;
            Ok(())
        } else {
            Err(format!(
                "the AMD performance monitoring did not change state (status {status})"
            ))
        }
    }

    /// The frame rate of the application drawing in exclusive full screen. `Ok(None)` when the
    /// driver reports none, which is the case whenever no such application is running or tracking
    /// is off.
    pub(super) fn frames_per_second(&self) -> Result<Option<i32>, String> {
        let Some(methods) = self.methods.filter(|_| self.tracking) else {
            return Ok(None);
        };
        let services = self.services as *mut Services;
        let mut fps: *mut Fps = std::ptr::null_mut();
        // SAFETY: `services` is live until `drop` and `fps` is a valid location for the
        // interface pointer.
        let status = unsafe { (methods.current_fps)(services, &raw mut fps) };
        if !SUCCEEDED.contains(&status) || fps.is_null() {
            return Ok(None);
        }
        // SAFETY: `fps` was returned by the call above; its first field is the method table.
        let table = unsafe { (*fps).vtable };
        // SAFETY: the table has the layout of `FpsVtable` and holds only plain data.
        let table = unsafe { table.read() };
        let mut value: c_int = 0;
        // SAFETY: `fps` is live and the function is its own method.
        let status = unsafe { (table.fps)(fps, &raw mut value) };
        // SAFETY: `fps` is released exactly once, here, and not used afterwards.
        let _count = unsafe { (table.release)(fps) };
        Ok(SUCCEEDED.contains(&status).then_some(value))
    }
}

impl Drop for Adlx {
    fn drop(&mut self) {
        if let Some(methods) = self.methods {
            let services = self.services as *mut Services;
            if self.tracking {
                // SAFETY: `services` is live and tracking was started on it.
                let _status = unsafe { (methods.stop_tracking)(services) };
            }
            // SAFETY: `services` is released exactly once and not used again.
            let _count = unsafe { (methods.release)(services) };
        }
        // SAFETY: the library is still loaded because its field is dropped after this body.
        let _status = unsafe { (self.terminate)() };
    }
}

/// Looks up a function and copies its address.
fn symbol<T: Copy>(library: &Library, name: &'static [u8]) -> Result<T, String> {
    // SAFETY: the caller names the function type that matches the exported symbol; the copied
    // pointer is only used while `library` stays loaded, which `Adlx` guarantees.
    let found: Result<libloading::Symbol<'_, T>, _> = unsafe { library.get(name) };
    found.map(|symbol| *symbol).map_err(|_| {
        format!(
            "the AMD ADLX library lacks {}",
            String::from_utf8_lossy(&name[..name.len() - 1])
        )
    })
}

/// The library is initialised once for the whole process. Every initialise and terminate cycle of
/// the vendor library leaks about two handles (measured), so a source that is created again, for
/// example after its job restarts, shares this one instead of starting another. It lives until the
/// process ends, which releases it.
static SHARED: OnceLock<Result<Mutex<Adlx>, String>> = OnceLock::new();

/// The process-wide instance, initialised on first use.
pub(super) fn shared() -> &'static Result<Mutex<Adlx>, String> {
    SHARED.get_or_init(|| Adlx::open().map(Mutex::new))
}
