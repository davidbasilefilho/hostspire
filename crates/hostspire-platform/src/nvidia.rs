//! NVIDIA temperature, power, clocks and fan through NVML, which the driver installs.

use std::ffi::OsString;

use nvml_wrapper::Nvml;
use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureSensor};

use crate::source::{Context, Source};
use crate::types::{Observation, Quantity, SourceStatus};

const NAME: &str = "nvidia.nvml";
const PROVIDES: &[Quantity] = &[
    Quantity::GpuMemUsed,
    Quantity::GpuTemp,
    Quantity::GpuPower,
    Quantity::GpuClock,
    Quantity::GpuMemClock,
    Quantity::GpuFan,
];

/// The NVML library as a source of readings.
pub(crate) struct NvidiaSource {
    state: Result<Nvml, String>,
}

impl NvidiaSource {
    /// Loads NVML from the system, never from the working directory or the search path.
    pub(crate) fn new() -> NvidiaSource {
        NvidiaSource {
            state: load().map_err(|reason| format!("NVML is not available: {reason}")),
        }
    }
}

#[cfg(windows)]
fn library_path() -> Result<OsString, String> {
    let directory = crate::windows::system::system_directory()
        .ok_or("the Windows system directory could not be determined")?;
    let path = directory.join("nvml.dll");
    if path.is_file() {
        Ok(path.into_os_string())
    } else {
        Err("the NVIDIA driver is not installed".to_owned())
    }
}

/// The dynamic loader finds this name in the system library directories only.
#[cfg(target_os = "linux")]
fn library_path() -> Result<OsString, String> {
    Ok(OsString::from("libnvidia-ml.so.1"))
}

#[cfg(target_os = "macos")]
fn library_path() -> Result<OsString, String> {
    Err("macOS has no NVIDIA driver".to_owned())
}

fn load() -> Result<Nvml, String> {
    let path = library_path()?;
    Nvml::builder()
        .lib_path(&path)
        .init()
        .map_err(|error| error.to_string())
}

impl Source for NvidiaSource {
    fn read(&mut self, context: &mut Context<'_>, out: &mut Vec<Observation>) -> SourceStatus {
        let nvml = match &self.state {
            Ok(nvml) => nvml,
            Err(reason) => return SourceStatus::unavailable(NAME, PROVIDES, reason.clone()),
        };
        let count = match nvml.device_count() {
            Ok(count) => count,
            Err(error) => return SourceStatus::unavailable(NAME, PROVIDES, error.to_string()),
        };
        for index in 0..count {
            let Ok(device) = nvml.device_by_index(index) else {
                continue;
            };
            let label = device
                .pci_info()
                .map(|pci| context.gpus.label(pci.bus))
                .unwrap_or_else(|_| format!("gpu{index}"));
            let label = Some(label);
            let readings = [
                (
                    Quantity::GpuMemUsed,
                    device.memory_info().ok().map(|memory| memory.used as f64),
                ),
                (
                    Quantity::GpuTemp,
                    device
                        .temperature(TemperatureSensor::Gpu)
                        .ok()
                        .map(f64::from),
                ),
                (
                    Quantity::GpuPower,
                    device
                        .power_usage()
                        .ok()
                        .map(|milliwatts| f64::from(milliwatts) / 1000.0),
                ),
                (
                    Quantity::GpuClock,
                    device.clock_info(Clock::Graphics).ok().map(f64::from),
                ),
                (
                    Quantity::GpuMemClock,
                    device.clock_info(Clock::Memory).ok().map(f64::from),
                ),
                (
                    Quantity::GpuFan,
                    device.fan_speed_rpm(0).ok().map(f64::from),
                ),
            ];
            for (quantity, value) in readings {
                out.extend(
                    value.and_then(|value| Observation::new(quantity, label.clone(), value)),
                );
            }
        }
        SourceStatus::working(NAME, PROVIDES)
    }
}
