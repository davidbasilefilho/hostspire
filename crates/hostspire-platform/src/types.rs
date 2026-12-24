//! Plain data returned by the sampler. None of it depends on another hostspire crate.

use std::path::PathBuf;
use std::time::Duration;

use time::OffsetDateTime;

/// What an [`Observation`] measures.
///
/// Percentages range from 0 to 100 of the machine or device. Clocks are in megahertz,
/// temperatures in degrees Celsius, power in watts, voltage in volts, sizes in bytes,
/// throughput in bytes per second, fans in revolutions per minute, the time of a disk operation
/// in milliseconds, page faults and reclaims per second, and a ratio is a plain number.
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
    /// How often a program waited for a page that had to be read from a disk, each second, over all
    /// programs. The major faults of Linux that compressed memory did not answer, and the hard
    /// faults of the processes on Windows.
    HardFaults,
    /// How often the memory manager read from a disk to bring pages in, each second. One read can
    /// answer many faults, or none when the pages are read ahead.
    PageReads,
    /// How often pages were brought back from memory that the system had compressed, each second.
    /// The program waits for the processor to unpack them and for no disk.
    CompressedFaults,
    /// How often a program that asked for memory had to free some itself first, each second.
    DirectReclaims,
    /// Bytes read back from the swap per second, compressed memory included.
    SwapIn,
    /// Bytes written to the swap per second, compressed memory included.
    SwapOut,
    /// Memory that the pages the system keeps compressed take: a compressed swap on Linux, the
    /// compression store on Windows.
    SwapCompressed,
    /// How many bytes of the swap fit in one byte of the memory it takes.
    SwapRatio,
    /// Size of the files kept in memory, in memory and in the swap together. They belong to no
    /// process.
    MemTmpfs,
    /// The part of the memory that files kept in memory and memory shared by programs take now,
    /// without what is in the swap.
    MemShmem,
    /// Share of the time in which some program waited for the processor.
    CpuStall,
    /// Share of the time in which some program waited for a disk.
    DiskStall,
    /// Share of the time in which every program that had work waited for a disk.
    DiskStallFull,
    /// Share of the time in which some program waited for memory.
    MemStall,
    /// Share of the time in which every program that had work waited for memory.
    MemStallFull,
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
    /// Memory that programs wanted on the graphics cards and that was moved to the system memory for
    /// lack of room.
    GpuMemEvicted,
    /// Use of the memory controller of the GPU, labelled with the GPU.
    GpuMemUtil,
    /// GPU edge temperature, labelled with the GPU.
    GpuTemp,
    /// GPU hot spot (junction) temperature, labelled with the GPU.
    GpuHotspotTemp,
    /// GPU memory temperature, labelled with the GPU.
    GpuMemTemp,
    /// GPU board or chip power, labelled with the GPU.
    GpuPower,
    /// The most power the GPU may draw, labelled with the GPU.
    GpuPowerLimit,
    /// Voltage of the graphics core, labelled with the GPU.
    GpuVoltage,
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
    /// The quantities this source provides when it works. A source that finds only some of them on
    /// this machine lists those, so that nobody is told that a reading works which never comes.
    pub provides: Vec<Quantity>,
    /// Whether it works.
    pub state: SourceState,
}

impl SourceStatus {
    pub(crate) fn working(name: &'static str, provides: &[Quantity]) -> SourceStatus {
        SourceStatus {
            name,
            provides: provides.to_vec(),
            state: SourceState::Working,
        }
    }

    pub(crate) fn unavailable(
        name: &'static str,
        provides: &[Quantity],
        reason: impl Into<String>,
    ) -> SourceStatus {
        SourceStatus {
            name,
            provides: provides.to_vec(),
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
    /// memory of the process, and on Linux read only for the programs that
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
    /// What the system may not say about it.
    pub details: ProcessDetails,
}

/// What a system may not say about a process. A detail that is absent was not read and is never a
/// zero: the system does not say it, or the process belongs to somebody else.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProcessDetails {
    /// Bytes of the process that are in the swap, compressed memory included. Linux only.
    pub swap_bytes: Option<u64>,
    /// How often the process waited for a page that was not in memory, each second over the last
    /// tick, compressed memory included.
    pub major_faults: Option<f64>,
    /// Memory of the graphics cards that the process takes.
    pub gpu_memory_bytes: Option<u64>,
    /// Bytes read from disks per second over the last tick. Linux only.
    pub disk_read: Option<f64>,
    /// Bytes written to disks per second over the last tick. Linux only.
    pub disk_write: Option<f64>,
    /// Bytes that the process asked to read per second over the last tick, from files, pipes and
    /// devices. What the cache in memory answered is in it.
    pub io_read: Option<f64>,
    /// Bytes that the process asked to write per second over the last tick, to files, pipes and
    /// devices.
    pub io_write: Option<f64>,
}

impl ProcessDetails {
    /// The details of two processes together. One that is absent from both stays absent.
    #[must_use]
    pub fn and(self, other: ProcessDetails) -> ProcessDetails {
        ProcessDetails {
            swap_bytes: both(self.swap_bytes, other.swap_bytes, u64::saturating_add),
            major_faults: both(self.major_faults, other.major_faults, |a, b| a + b),
            gpu_memory_bytes: both(
                self.gpu_memory_bytes,
                other.gpu_memory_bytes,
                u64::saturating_add,
            ),
            disk_read: both(self.disk_read, other.disk_read, |a, b| a + b),
            disk_write: both(self.disk_write, other.disk_write, |a, b| a + b),
            io_read: both(self.io_read, other.io_read, |a, b| a + b),
            io_write: both(self.io_write, other.io_write, |a, b| a + b),
        }
    }
}

fn both<T>(a: Option<T>, b: Option<T>, sum: impl FnOnce(T, T) -> T) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(sum(a, b)),
        (a, b) => a.or(b),
    }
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
