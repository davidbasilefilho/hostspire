//! Everything hostspire reads from the operating system, behind one safe interface that is the
//! same on Windows, Linux and macOS.
//!
//! Each system has its own module with the same function names and signatures, and Cargo compiles
//! only the current one with its dependencies. Parsing of what the system returns is kept apart
//! from the calls that obtain it, so fixtures test it on any system. Only files named `ffi.rs`
//! contain `unsafe`, and none of them exposes a raw pointer, handle or foreign type. This crate
//! depends on no other hostspire crate: it returns plain types that the caller maps to its own.
//!
//! Everything here is passive. A function does one step when called; it starts no thread, timer
//! or retry, because the caller's supervisor owns all of that. Two functions wait, and say so:
//! [`wait_for_end`] blocks until the session ends, on a thread that the caller owns, and stopping
//! the service on macOS waits up to 30 s for launchd to let go of the agent, because loading it
//! again before then fails. The one exception is the frame rate, which the caller asks for by
//! naming a helper program in [`SamplerConfig`]: while tracking is on, the sampler keeps that
//! program running as a process of its own, with a thread that reads what it says, replaces it
//! and restarts it after a failure; see [`FpsHelper`].

mod boot;
mod command;
mod events;
mod executable;
mod fps;
mod games;
mod handles;
mod identity;
mod inventory;
#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(any(target_os = "macos", test))]
mod macos;
// NVML exists on Windows and Linux; other builds compile it only because the test build of
// `linux` uses it.
#[cfg(any(windows, target_os = "linux", test))]
mod nvidia;
mod sampler;
mod service;
mod session;
// Only the Windows firmware table is read as SMBIOS, so only Windows and the tests compile it.
#[cfg(any(windows, test))]
mod smbios;
mod source;
// Never compiled for Windows: see the module documentation.
#[cfg(not(windows))]
mod sysinfo_processes;
mod types;
mod update;
// Read only for Windows executables.
#[cfg(any(windows, test))]
mod versioninfo;
#[cfg(any(windows, test))]
mod wevt;
#[cfg(windows)]
mod windows;
#[cfg(any(windows, test))]
mod winproc;
#[cfg(any(windows, test))]
mod wintask;

#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "macos")]
use macos as os;
#[cfg(windows)]
use windows as os;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
compile_error!("hostspire-platform supports Windows, Linux and macOS");

pub use boot::boot_time;
pub use events::{EventClass, EventRead, Level, RawEvent, read_events};
pub use executable::{ExecutableInfo, executable_info, is_wine_loader};
pub use fps::{FpsHelper, FpsHelperError, run_fps_helper};
pub use games::{GameRoots, game_roots};
pub use handles::open_handle_count;
pub use identity::{Identity, identity};
pub use inventory::{
    BoardInfo, CpuInfo, DiskInfo, DisplayInfo, GpuInfo, Inventory, InventoryPart, InventoryReport,
    MemoryModuleInfo, OsInfo, SecurityInfo, SoftwareInfo, ToolchainInfo, collect_inventory,
};
pub use sampler::{Sampler, SamplerConfig};
pub use service::{
    InstallOutcome, Registration, RunState, ServiceError, ServiceSpec, ServiceStatus, hold,
    install, registration, restart, restart_self, start, status, stop, uninstall,
};
pub use session::{EndKind, SessionError, wait_for_end};
pub use types::{
    Diagnostic, Foreground, Observation, ProcessInfo, Quantity, SourceState, SourceStatus, Tick,
};
pub use update::{replace_executable, restore_executable};
