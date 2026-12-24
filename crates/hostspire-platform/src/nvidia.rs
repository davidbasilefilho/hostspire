//! NVIDIA memory, temperature, power, clocks and fan through NVML, which the driver installs.

use std::ffi::OsString;
use std::time::{Duration, Instant};

use nvml_wrapper::Nvml;
use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureSensor};

use crate::source::{Context, Source};
use crate::types::{Observation, Quantity, SourceStatus};

const NAME: &str = "nvidia.nvml";
const PROVIDES: &[Quantity] = &[
    Quantity::GpuMemUsed,
    Quantity::GpuMemUtil,
    Quantity::GpuTemp,
    Quantity::GpuPower,
    Quantity::GpuPowerLimit,
    Quantity::GpuClock,
    Quantity::GpuMemClock,
    Quantity::GpuFan,
];

/// How long after a failure to load NVML, or after it stopped answering, it is loaded again. A
/// driver that was installed or updated while the service runs leaves the library that was loaded
/// unusable, and one that was not there is there after it is installed.
const RELOAD_AFTER: Duration = Duration::from_secs(300);

/// The NVML library as a source of readings.
pub(crate) struct NvidiaSource {
    state: Result<Nvml, String>,
    /// When the library is loaded again, while it is not loaded.
    reload_at: Option<Instant>,
}

impl NvidiaSource {
    /// Loads NVML from the system, never from the working directory or the search path.
    pub(crate) fn new() -> NvidiaSource {
        let state = connect();
        let reload_at = state.is_err().then(|| Instant::now() + RELOAD_AFTER);
        NvidiaSource { state, reload_at }
    }
}

fn connect() -> Result<Nvml, String> {
    load().map_err(|reason| format!("NVML is not available: {reason}"))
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

fn load() -> Result<Nvml, String> {
    let path = library_path()?;
    Nvml::builder()
        .lib_path(&path)
        .init()
        .map_err(|error| error.to_string())
}

impl Source for NvidiaSource {
    fn read(&mut self, context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        if self.state.is_err() && self.reload_at.is_some_and(|at| Instant::now() >= at) {
            self.state = connect();
            self.reload_at = self.state.is_err().then(|| Instant::now() + RELOAD_AFTER);
        }
        let result = match &self.state {
            Ok(nvml) => read_devices(nvml, context, out),
            Err(reason) => return SourceStatus::unavailable(NAME, PROVIDES, reason.clone()),
        };
        match result {
            Ok(()) => SourceStatus::working(NAME, PROVIDES),
            Err(reason) => {
                // The library is let go and loaded again later.
                self.state = Err(reason.clone());
                self.reload_at = Some(Instant::now() + RELOAD_AFTER);
                SourceStatus::unavailable(NAME, PROVIDES, reason)
            }
        }
    }
}

/// Reads every device. An error when NVML lists none or gives no reading of any: a library that
/// answers with nothing does not work, whatever it says.
fn read_devices(
    nvml: &Nvml,
    context: &mut Context,
    out: &mut Vec<Observation>,
) -> Result<(), String> {
    let before = out.len();
    let count = nvml.device_count().map_err(|error| error.to_string())?;
    if count == 0 {
        return Err("NVML lists no device".to_owned());
    }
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
                Quantity::GpuPowerLimit,
                device
                    .enforced_power_limit()
                    .ok()
                    .map(|milliwatts| f64::from(milliwatts) / 1000.0),
            ),
            (
                Quantity::GpuMemUtil,
                device
                    .utilization_rates()
                    .ok()
                    .map(|rates| f64::from(rates.memory.min(100))),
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
            out.extend(value.and_then(|value| Observation::new(quantity, label.clone(), value)));
        }
    }
    if out.len() == before {
        return Err("NVML gave no reading for any device".to_owned());
    }
    Ok(())
}
