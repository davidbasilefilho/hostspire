//! Everything hostspire reads from the operating system, behind one safe interface that is the
//! same on Windows, Linux and macOS.
//!
//! Each system has its own module with the same function names and signatures, and Cargo compiles
//! only the current one with its dependencies. Parsing of what the system returns is kept apart
//! from the calls that obtain it, so fixtures test it on any system. Only files named `ffi.rs`
//! contain `unsafe`, and none of them exposes a raw pointer, handle or foreign type. This crate
//! depends on no other hostspire crate: it returns plain types that the caller maps to its own.
//!
//! Everything here is passive. A function does one step when called; it starts no thread, timer,
//! sleep or retry, because the caller's supervisor owns all of that.

mod command;
mod events;
mod executable;
mod games;
mod handles;
mod identity;
mod inventory;
#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(any(target_os = "macos", test))]
mod macos;
mod nvidia;
mod sampler;
mod service;
mod smbios;
mod source;
mod types;
mod versioninfo;
#[cfg(any(windows, test))]
mod wevt;
#[cfg(any(windows, test))]
mod wintask;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "macos")]
use macos as os;
#[cfg(windows)]
use windows as os;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
compile_error!("hostspire-platform supports Windows, Linux and macOS");

pub use events::{EventClass, EventRead, Level, RawEvent, read_events};
pub use executable::{ExecutableInfo, executable_info};
pub use games::{GameRoots, game_roots};
pub use handles::open_handle_count;
pub use identity::{Identity, identity};
pub use inventory::{
    BoardInfo, CpuInfo, DiskInfo, DisplayInfo, GpuInfo, Inventory, InventoryReport,
    MemoryModuleInfo, OsInfo, SecurityInfo, SoftwareInfo, ToolchainInfo, collect_inventory,
};
pub use sampler::{Sampler, SamplerConfig};
pub use service::{
    InstallOutcome, Registration, RunState, ServiceError, ServiceSpec, ServiceStatus, install,
    restart, start, status, stop, uninstall,
};
pub use types::{
    Diagnostic, Foreground, Observation, ProcessInfo, Quantity, SourceState, SourceStatus, Tick,
};
