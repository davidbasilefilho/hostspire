//! Plain data returned by the sampler. None of it depends on another hostspire crate.

use std::path::PathBuf;
use std::time::Duration;

use time::OffsetDateTime;

/// What an [`Observation`] measures.
///
/// Percentages range from 0 to 100 of the machine or device. Clocks are in megahertz,
/// temperatures in degrees Celsius, power in watts, voltage in volts, sizes in bytes,
/// throughput in bytes per second, fans in revolutions per minute, the time of a disk operation
/// in milliseconds and page faults per second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Quantity {
    /// Utilisation of the whole CPU.
    CpuUtil,
    /// Utilisation of one logical core, labelled with its index.
    CpuCoreUtil,
    /// Clock of the CPU, the mean over its cores.
    CpuClock,
    /// Clock of one logical core, labelled with its index.
    CpuCoreClock,
    /// CPU package temperature.
    CpuTemp,
    /// CPU package power.
    CpuPower,
    /// CPU core voltage.
    CpuVoltage,
    /// Load average over the last minute.
    LoadAverage,
    /// Memory in use: total minus available.
    MemUsed,
    /// Memory available to programs without swapping.
    MemAvailable,
    /// Swap or page file in use.
    SwapUsed,
    /// Bytes read from all disks per second.
    DiskRead,
    /// Bytes written to all disks per second.
    DiskWrite,
    /// Free space of a volume, labelled with the volume.
    DiskFree,
    /// Mean time a read took, from the request to the answer, over all disks and the whole tick.
    /// Absent for a tick in which no disk was read.
    DiskReadLatency,
    /// Mean time a write took, over all disks and the whole tick. Absent for a tick in which no
    /// disk was written.
    DiskWriteLatency,
    /// Mean number of requests waiting for or served by the disks, summed over all disks and
    /// averaged over the tick.
    DiskQueue,
    /// How often pages had to be read from a disk, each second: the paging reads of Windows and the
    /// major faults of Linux.
    HardFaults,
    /// Share of the processor's time spent in hardware interrupts, over all logical cores.
    CpuInterrupt,
    /// Share of the processor's time spent in deferred procedure calls (software interrupts on
    /// Linux), over all logical cores.
    CpuDpc,
    /// How much of its full performance the processor may reach; 100 is no limit.
    CpuLimit,
    /// System memory in use by the graphics cards, which is shared with the processor.
    GpuMemShared,
    /// Utilisation of the busiest engine of one type on any graphics card, labelled with the
    /// type of engine.
    GpuEngineUtil,
    /// Bytes received on all network interfaces per second.
    NetReceive,
    /// Bytes sent on all network interfaces per second.
    NetSend,
    /// GPU utilisation, labelled with the GPU.
    GpuUtil,
    /// GPU memory in use, labelled with the GPU.
    GpuMemUsed,
    /// GPU edge temperature, labelled with the GPU.
    GpuTemp,
    /// GPU hot spot (junction) temperature, labelled with the GPU.
    GpuHotspotTemp,
    /// GPU memory temperature, labelled with the GPU.
    GpuMemTemp,
    /// GPU board or chip power, labelled with the GPU.
    GpuPower,
    /// GPU graphics clock, labelled with the GPU.
    GpuClock,
    /// GPU memory clock, labelled with the GPU.
    GpuMemClock,
    /// GPU fan speed, labelled with the GPU.
    GpuFan,
    /// Temperature of another sensor, labelled with the sensor.
    SensorTemp,
    /// Fan speed of another sensor, labelled with the sensor.
    SensorFan,
    /// Battery charge.
    BatteryCharge,
    /// Battery power, positive while charging and negative while discharging.
    BatteryPower,
    /// Frames that the display of the window in front is given each second, those that a game or a
    /// driver generated included.
    Fps,
}

/// One value read from the machine. Values are always finite.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    /// What was measured.
    pub quantity: Quantity,
    /// Tells apart several instances: a core index, a volume, a GPU or a sensor.
    pub label: Option<String>,
    /// The value, in the unit of its quantity.
    pub value: f64,
}

impl Observation {
    /// Returns `None` for a value that is not finite, so that no reading is ever invented.
    #[must_use]
    pub fn new(quantity: Quantity, label: Option<String>, value: f64) -> Option<Observation> {
        value.is_finite().then_some(Observation {
            quantity,
            label,
            value,
        })
    }
}

/// Whether a source of readings works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceState {
    /// The source answered on the last tick.
    Working,
    /// The source does not answer, and why.
    Unavailable {
        /// A sentence a person can act on, without paths, user names or addresses.
        reason: String,
    },
}

/// What one source provides and whether it works, as of the last tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceStatus {
    /// Stable identifier, such as `amd.adl`.
    pub name: &'static str,
    /// The quantities this source provides when it works.
    pub provides: &'static [Quantity],
    /// Whether it works.
    pub state: SourceState,
}

impl SourceStatus {
    pub(crate) fn working(name: &'static str, provides: &'static [Quantity]) -> SourceStatus {
        SourceStatus {
            name,
            provides,
            state: SourceState::Working,
        }
    }

    pub(crate) fn unavailable(
        name: &'static str,
        provides: &'static [Quantity],
        reason: impl Into<String>,
    ) -> SourceStatus {
        SourceStatus {
            name,
            provides,
            state: SourceState::Unavailable {
                reason: reason.into(),
            },
        }
    }
}

/// One running process.
///
/// Paths are for classification inside the process that reads them and must not be stored or
/// sent: they can contain a user name. The command line, environment and window titles are
/// never read, and no process is opened for more than its image path: on Windows the list comes
/// from one system-wide query and the path from the limited query right, so a program that
/// guards its memory is never touched.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessInfo {
    /// Identifier of the process.
    pub pid: u32,
    /// Identifier of its parent, when the system reports one.
    pub parent: Option<u32>,
    /// File name of the executable without its directory. For a Windows program that runs under
    /// Wine or Proton (see [`is_wine_loader`](crate::is_wine_loader)) it is the name the system
    /// gives the process, the Windows program's own, which the system may cut short.
    pub name: String,
    /// Full path of the executable, when readable. It is read again on every tick, so a process
    /// that executes another program changes it.
    pub exe: Option<PathBuf>,
    /// Working directory. Always `None` on Windows, which cannot give it without reading the
    /// memory of the process, and on Linux and macOS read only for the programs that
    /// [`SamplerConfig::working_directory_of`](crate::SamplerConfig::working_directory_of) names
    /// and for those that run under Wine or Proton.
    pub cwd: Option<PathBuf>,
    /// When the process started, when the system says.
    pub started_at: Option<OffsetDateTime>,
    /// Percent of the whole machine over the last tick; `None` until it was measured.
    pub cpu_percent: Option<f64>,
    /// Memory held by the process in bytes (working set or resident size).
    pub memory_bytes: u64,
    /// GPU utilisation of the process, when the system reports it.
    pub gpu_percent: Option<f64>,
    /// Bytes the process has read from disks since it started, when the system reports it.
    pub disk_read_bytes: Option<u64>,
    /// Bytes the process has written to disks since it started, when the system reports it.
    pub disk_written_bytes: Option<u64>,
}

/// The application the person is using right now. The window title is never read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Foreground {
    /// Identifier of its process.
    pub pid: u32,
    /// File name of its executable without its directory.
    pub name: String,
}

/// Everything read in one tick.
#[derive(Debug, Clone, PartialEq)]
pub struct Tick {
    /// Time since the previous tick; `None` on the first.
    pub elapsed: Option<Duration>,
    /// Readings. A source that failed contributes none.
    pub observations: Vec<Observation>,
    /// Every process the system lists.
    pub processes: Vec<ProcessInfo>,
    /// The foreground application, where the platform exposes it.
    pub foreground: Option<Foreground>,
    /// Number of logical cores, the denominator of per-process CPU percentages.
    pub logical_cores: usize,
    /// The state of every source on this tick.
    pub sources: Vec<SourceStatus>,
}

/// Why a part of what was asked for is missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Which part, such as `disks`.
    pub source: &'static str,
    /// A sentence a person can act on, without paths, user names or addresses.
    pub reason: String,
}
