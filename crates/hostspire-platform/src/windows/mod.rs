//! Windows sources.

pub(crate) mod adl;
mod counters;
mod displays;
mod events;
mod firmware;
mod frames;
mod inventory;
pub(crate) mod processes;
pub(crate) mod service;
pub(crate) mod session;
pub(crate) mod system;
mod versioninfo;

use crate::nvidia::NvidiaSource;
use crate::source::{Context, ForegroundSource, Missing, Source};
use crate::types::{Observation, Quantity, SourceStatus};

/// Battery charge from the system power status.
struct Battery;

const BATTERY: &[Quantity] = &[Quantity::BatteryCharge];
const BATTERY_FLAG_NONE: u8 = 128;
const UNKNOWN: u8 = 255;

impl Source for Battery {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        const NAME: &str = "windows.battery";
        let Some(status) = system::power_status() else {
            return SourceStatus::unavailable(NAME, BATTERY, "the power status could not be read");
        };
        if status.battery_flag != UNKNOWN && status.battery_flag & BATTERY_FLAG_NONE != 0 {
            return SourceStatus::unavailable(NAME, BATTERY, "this machine has no battery");
        }
        if status.battery_flag == UNKNOWN || status.battery_percent == UNKNOWN {
            return SourceStatus::unavailable(NAME, BATTERY, "the battery state is unknown");
        }
        if status.battery_percent > 100 {
            return SourceStatus::unavailable(NAME, BATTERY, "the battery charge is out of range");
        }
        out.extend(Observation::new(
            Quantity::BatteryCharge,
            None,
            f64::from(status.battery_percent),
        ));
        SourceStatus::working(NAME, BATTERY)
    }
}

struct Foreground;

impl ForegroundSource for Foreground {
    fn pid(&mut self) -> Result<Option<u32>, String> {
        Ok(system::foreground_pid())
    }
}

pub(crate) use events::events;
pub(crate) use inventory::inventory;
pub(crate) use session::wait_for_session_end;

pub(crate) fn sources() -> Vec<Box<dyn Source>> {
    vec![
        Box::new(counters::ClockSource::new()),
        Box::new(counters::CpuPowerSource::new()),
        Box::new(counters::PageFileSource::new()),
        Box::new(adl::AmdSource::new()),
        Box::new(NvidiaSource::new()),
        Box::new(counters::GpuMemorySource::new()),
        Box::new(counters::SharedMemorySource::new()),
        Box::new(counters::DiskSource::new()),
        Box::new(counters::PageReadSource::new()),
        Box::new(counters::InterruptSource::new()),
        Box::new(counters::LimitSource::new()),
        Box::new(frames::FrameSource::new()),
        Box::new(Battery),
        Box::new(Missing::new(
            "windows.cpu-sensors",
            &[Quantity::CpuTemp, Quantity::CpuVoltage],
            "Windows exposes CPU temperature and voltage only to a kernel driver, which hostspire never installs",
        )),
        Box::new(Missing::new(
            "windows.memory",
            &[
                Quantity::CompressedFaults,
                Quantity::DirectReclaims,
                Quantity::SwapIn,
                Quantity::SwapOut,
                Quantity::SwapRatio,
            ],
            "Windows counts the pages that it reads and writes with those of ordinary files, and not what goes through its compressed memory",
        )),
        Box::new(Missing::new(
            "windows.memory-files",
            &[Quantity::MemTmpfs, Quantity::MemShmem],
            "Windows keeps no file system in memory",
        )),
        Box::new(Missing::new(
            "windows.stalls",
            &[
                Quantity::CpuStall,
                Quantity::DiskStall,
                Quantity::DiskStallFull,
                Quantity::MemStall,
                Quantity::MemStallFull,
            ],
            "Windows does not count the time that programs wait for the processor, a disk or memory",
        )),
        Box::new(Missing::new(
            "windows.gpu-evicted",
            &[Quantity::GpuMemEvicted],
            "Windows says how much system memory the graphics cards use (gpu.mem.shared) and not how much of it was moved out of a card",
        )),
        Box::new(Missing::new(
            "windows.amd-power-limit",
            &[Quantity::GpuPowerLimit],
            "the library of AMD gives the power limit only through its interface for overclocking, which hostspire does not use; NVIDIA cards give it",
        )),
        Box::new(Missing::new(
            "windows.sensors",
            &[
                Quantity::SensorTemp,
                Quantity::SensorFan,
                Quantity::BatteryPower,
            ],
            "Windows has no sensor interface for these that works without elevation",
        )),
    ]
}

pub(crate) fn foreground() -> Box<dyn ForegroundSource> {
    Box::new(Foreground)
}

/// The folder that the developer tools are run from: the system folder, where no project file
/// chooses a version.
pub(crate) fn probe_directory() -> Option<std::path::PathBuf> {
    system::system_directory()
}

/// Number of handles this process holds open.
pub(crate) fn open_handle_count() -> Option<usize> {
    system::open_handle_count()
}

/// Product name and version from the executable's version resource.
pub(crate) use versioninfo::executable_info;

/// Steam from the registry, and the Epic manifests under `ProgramData`.
pub(crate) fn game_roots() -> crate::games::GameRoots {
    use std::path::PathBuf;
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};

    let registered = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(r"Software\Valve\Steam", KEY_READ)
        .and_then(|key| key.get_value::<String, _>("SteamPath"))
        .ok()
        .map(PathBuf::from);
    let default =
        std::env::var_os("ProgramFiles(x86)").map(|base| PathBuf::from(base).join("Steam"));
    let epic = std::env::var_os("ProgramData")
        .map(|base| PathBuf::from(base).join(r"Epic\EpicGamesLauncher\Data\Manifests"))
        .filter(|path| path.is_dir());
    crate::games::GameRoots {
        steam: crate::games::first_steam(registered.into_iter().chain(default)),
        epic_manifests: epic,
        legendary: Vec::new(),
    }
}
