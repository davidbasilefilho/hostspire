use serde::{Deserialize, Serialize};

/// What the machine is. Serial numbers, user names and network addresses are never part of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Inventory {
    /// The operating system.
    pub os: Os,
    /// The processor.
    pub cpu: Cpu,
    /// The motherboard and its firmware.
    pub board: Board,
    /// The installed memory modules.
    pub memory: Vec<MemoryModule>,
    /// Total installed memory in bytes, when the system reports it.
    pub memory_total_bytes: Option<u64>,
    /// The graphics adapters.
    pub gpus: Vec<Gpu>,
    /// The physical disks.
    pub disks: Vec<Disk>,
    /// The connected displays.
    pub displays: Vec<Display>,
    /// Security features that affect performance or stability.
    pub security: SecurityState,
    /// Developer toolchains found on `PATH`.
    pub toolchains: Vec<Toolchain>,
    /// Installed software.
    pub software: Vec<Software>,
}

/// The operating system.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Os {
    /// Edition or distribution name, such as `Windows 11 Pro`.
    pub name: String,
    /// Release version, when the system reports one.
    pub version: Option<String>,
    /// Build number, when the system reports one.
    pub build: Option<String>,
    /// Kernel version, when the system reports one.
    pub kernel: Option<String>,
    /// CPU architecture the system runs on, such as `x86_64` or `aarch64`.
    pub arch: String,
}

/// The processor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cpu {
    /// Marketing name of the processor.
    pub model: String,
    /// Physical core count, when the system reports it.
    pub physical_cores: Option<u32>,
    /// Logical core (hardware thread) count, when the system reports it.
    pub logical_cores: Option<u32>,
}

/// The motherboard and its firmware.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Board {
    /// Manufacturer of the board.
    pub vendor: Option<String>,
    /// Model name of the board.
    pub model: Option<String>,
    /// Firmware (BIOS or UEFI) version.
    pub bios_version: Option<String>,
    /// Firmware release date, as the system reports it.
    pub bios_date: Option<String>,
}

/// One installed memory module.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryModule {
    /// Name of the slot the module sits in.
    pub slot: Option<String>,
    /// Capacity in bytes.
    pub size_bytes: Option<u64>,
    /// Manufacturer part number. This is not a serial number.
    pub part_number: Option<String>,
    /// Speed the module is rated for, in megatransfers per second.
    pub rated_mts: Option<u32>,
    /// Speed the module runs at, in megatransfers per second.
    pub configured_mts: Option<u32>,
}

/// One graphics adapter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gpu {
    /// Name of the adapter.
    pub name: String,
    /// Dedicated video memory in bytes.
    pub vram_bytes: Option<u64>,
    /// Version of the installed driver.
    pub driver_version: Option<String>,
}

/// One physical disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Disk {
    /// Model name of the disk.
    pub model: Option<String>,
    /// Kind of disk, such as `SSD` or `HDD`.
    pub kind: Option<String>,
    /// Capacity in bytes.
    pub size_bytes: Option<u64>,
}

/// One connected display.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Display {
    /// Name of the display, when the system reports one.
    pub name: Option<String>,
    /// Horizontal resolution in pixels.
    pub width: u32,
    /// Vertical resolution in pixels.
    pub height: u32,
    /// Refresh rate in hertz.
    pub refresh_hz: Option<f64>,
}

/// `None` means the state could not be read without elevation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityState {
    /// Whether Secure Boot is on.
    pub secure_boot: Option<bool>,
    /// Whether memory integrity (hypervisor-protected code integrity) is on.
    pub memory_integrity: Option<bool>,
}

/// A developer toolchain found on `PATH`.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(default)]
pub struct Toolchain {
    /// Name of the tool, such as `rustc`.
    pub name: String,
    /// Version the tool reports.
    pub version: String,
}

/// One installed piece of software.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(default)]
pub struct Software {
    /// Name the system lists it under.
    pub name: String,
    /// Version the system lists it with.
    pub version: Option<String>,
}
