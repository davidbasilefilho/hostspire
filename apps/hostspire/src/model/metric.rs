use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

macro_rules! metrics {
    ($($(#[$doc:meta])* $variant:ident => $name:literal, $unit:ident;)+) => {
        /// What a reading measures. The name is stored and synchronised, so it never changes meaning.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum Metric { $($(#[$doc])* #[serde(rename = $name)] $variant,)+ }

        impl Metric {
            /// Every metric, in declaration order.
            pub const ALL: &'static [Metric] = &[$(Metric::$variant,)+];

            /// The stable name that is stored and synchronised, such as `cpu.util`.
            pub const fn name(self) -> &'static str {
                match self { $(Metric::$variant => $name,)+ }
            }

            /// The unit a reading of this metric is measured in.
            pub const fn unit(self) -> Unit {
                match self { $(Metric::$variant => Unit::$unit,)+ }
            }

            /// Finds the metric with the given stored [`name`](Metric::name), or `None` when no
            /// metric has it.
            pub fn from_name(name: &str) -> Option<Metric> {
                match name { $($name => Some(Metric::$variant),)+ _ => None }
            }
        }
    };
}

metrics! {
    /// Utilisation of the whole processor.
    CpuUtil => "cpu.util", Percent;
    /// Utilisation of one core, labelled with its index.
    CpuCoreUtil => "cpu.core.util", Percent;
    /// Average clock frequency of the processor.
    CpuClock => "cpu.clock", Megahertz;
    /// Clock frequency of one core, labelled with its index.
    CpuCoreClock => "cpu.core.clock", Megahertz;
    /// Processor temperature, where the platform exposes it without elevation.
    CpuTemp => "cpu.temp", Celsius;
    /// Processor package power, where the platform exposes it without elevation.
    CpuPower => "cpu.power", Watts;
    /// Processor voltage, where the platform exposes it without elevation.
    CpuVoltage => "cpu.voltage", Volts;
    /// Load average over one minute, on systems that have one.
    LoadAverage => "cpu.load1", Count;
    /// Memory in use.
    MemUsed => "mem.used", Bytes;
    /// Memory available to start programs without swapping.
    MemAvailable => "mem.available", Bytes;
    /// Swap or page file in use.
    SwapUsed => "swap.used", Bytes;
    /// Disk read throughput, over all disks.
    DiskRead => "disk.read", BytesPerSecond;
    /// Disk write throughput, over all disks.
    DiskWrite => "disk.write", BytesPerSecond;
    /// Free space of one volume, labelled with the volume.
    DiskFree => "disk.free", Bytes;
    /// Mean time a disk read took, over all disks. Absent while no disk was read.
    DiskReadLatency => "disk.latency.read", Milliseconds;
    /// Mean time a disk write took, over all disks. Absent while no disk was written.
    DiskWriteLatency => "disk.latency.write", Milliseconds;
    /// Mean number of requests waiting for the disks or served by them, summed over all disks.
    DiskQueue => "disk.queue", Count;
    /// How often a program waited for a page that had to be read from a disk, each second, over all
    /// programs.
    HardFaults => "mem.faults.hard", PerSecond;
    /// How often the memory manager of Windows read from a disk to bring pages in, each second.
    PageReads => "mem.page.reads", PerSecond;
    /// How often pages were brought back from compressed memory, each second, with no disk involved.
    CompressedFaults => "mem.faults.compressed", PerSecond;
    /// How often a program that asked for memory had to free some itself first, each second.
    DirectReclaims => "mem.reclaim.direct", PerSecond;
    /// What was read back from the swap, compressed memory included.
    SwapIn => "swap.in", BytesPerSecond;
    /// What was written to the swap, compressed memory included.
    SwapOut => "swap.out", BytesPerSecond;
    /// Memory that the pages the system keeps compressed take.
    SwapCompressed => "swap.compressed", Bytes;
    /// How many bytes of the swap fit in one byte of the memory it takes.
    SwapRatio => "swap.ratio", Count;
    /// Size of the files kept in memory, the part that is in the swap included. They belong to no
    /// process, so adding up the memory of the programs does not find them.
    MemTmpfs => "mem.tmpfs", Bytes;
    /// Memory that files kept in memory and memory shared by programs take now.
    MemShmem => "mem.shmem", Bytes;
    /// Share of the time in which some program waited for the processor.
    CpuStall => "cpu.stall", Percent;
    /// Share of the time in which some program waited for a disk.
    DiskStall => "disk.stall", Percent;
    /// Share of the time in which every program that had work waited for a disk.
    DiskStallFull => "disk.stall.full", Percent;
    /// Share of the time in which some program waited for memory.
    MemStall => "mem.stall", Percent;
    /// Share of the time in which every program that had work waited for memory.
    MemStallFull => "mem.stall.full", Percent;
    /// Share of the processor's time spent in hardware interrupts.
    CpuInterrupt => "cpu.interrupt", Percent;
    /// Share of the processor's time spent in deferred procedure calls, which are the software
    /// interrupts on Linux.
    CpuDpc => "cpu.dpc", Percent;
    /// How much of its full performance the processor may reach; below 100 it is held back.
    CpuLimit => "cpu.limit", Percent;
    /// System memory in use by the graphics cards, which is shared with the processor.
    GpuMemShared => "gpu.mem.shared", Bytes;
    /// Utilisation of the busiest engine of one type on any graphics card, labelled with the type.
    GpuEngineUtil => "gpu.engine.util", Percent;
    /// Network receive throughput, over all interfaces.
    NetReceive => "net.rx", BytesPerSecond;
    /// Network send throughput, over all interfaces.
    NetSend => "net.tx", BytesPerSecond;
    /// Graphics processor utilisation.
    GpuUtil => "gpu.util", Percent;
    /// Video memory in use.
    GpuMemUsed => "gpu.mem.used", Bytes;
    /// Memory that programs wanted on the graphics cards and that was moved to the system memory for
    /// lack of room.
    GpuMemEvicted => "gpu.mem.evicted", Bytes;
    /// Use of the memory controller of the graphics card.
    GpuMemUtil => "gpu.mem.util", Percent;
    /// Graphics processor temperature.
    GpuTemp => "gpu.temp", Celsius;
    /// Hottest point of the graphics processor.
    GpuHotspotTemp => "gpu.temp.hotspot", Celsius;
    /// Video memory temperature.
    GpuMemTemp => "gpu.temp.mem", Celsius;
    /// Graphics card power draw.
    GpuPower => "gpu.power", Watts;
    /// The most power the graphics card may draw. A card whose draw stays at it is held back by it.
    GpuPowerLimit => "gpu.power.limit", Watts;
    /// Voltage of the graphics core.
    GpuVoltage => "gpu.voltage", Volts;
    /// Graphics processor clock frequency.
    GpuClock => "gpu.clock", Megahertz;
    /// Video memory clock frequency.
    GpuMemClock => "gpu.clock.mem", Megahertz;
    /// Graphics card fan speed.
    GpuFan => "gpu.fan", Rpm;
    /// Temperature of one sensor, labelled with the sensor.
    SensorTemp => "sensor.temp", Celsius;
    /// Fan speed of one sensor, labelled with the sensor.
    SensorFan => "sensor.fan", Rpm;
    /// Battery charge level.
    BatteryCharge => "battery.charge", Percent;
    /// Battery charge or discharge power.
    BatteryPower => "battery.power", Watts;
    /// Processor use of one executable, as a percentage of the whole machine.
    ProcessCpu => "process.cpu", Percent;
    /// Memory use of one executable.
    ProcessMem => "process.mem", Bytes;
    /// Graphics processor use of one executable.
    ProcessGpu => "process.gpu", Percent;
    /// The part of one executable that is in the swap, compressed memory included.
    ProcessSwap => "process.swap", Bytes;
    /// How often one executable waited for a page that was not in memory, each second, compressed
    /// memory included.
    ProcessFaults => "process.faults", PerSecond;
    /// Video memory that one executable takes.
    ProcessGpuMem => "process.gpu.mem", Bytes;
    /// Bytes that one executable read from the disks each second.
    ProcessDiskRead => "process.disk.read", BytesPerSecond;
    /// Bytes that one executable wrote to the disks each second.
    ProcessDiskWrite => "process.disk.write", BytesPerSecond;
    /// Bytes that one executable asked to read each second, from files, pipes and devices, whether a
    /// disk or the cache in memory answered.
    ProcessIoRead => "process.io.read", BytesPerSecond;
    /// Bytes that one executable asked to write each second, to files, pipes and devices.
    ProcessIoWrite => "process.io.write", BytesPerSecond;
    /// Frames that the display is given each second while a game is in the foreground, those that
    /// the game or the graphics driver generated included.
    FrameRate => "app.fps", FramesPerSecond;
}

impl Metric {
    /// Whether the readings of this percentage are usually a fraction of one percent, so that they are
    /// kept and shown in hundredths and not in tenths.
    pub(crate) const fn is_small_share(self) -> bool {
        matches!(
            self,
            Metric::CpuInterrupt
                | Metric::CpuDpc
                | Metric::CpuStall
                | Metric::DiskStall
                | Metric::DiskStallFull
                | Metric::MemStall
                | Metric::MemStallFull
        )
    }
}

/// Unit of a metric. Percentages of the whole machine range from 0 to 100.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    /// A percentage, from 0 to 100.
    Percent,
    /// Megahertz.
    Megahertz,
    /// Degrees Celsius.
    Celsius,
    /// Watts.
    Watts,
    /// Volts.
    Volts,
    /// Bytes.
    Bytes,
    /// Bytes per second.
    BytesPerSecond,
    /// Revolutions per minute.
    Rpm,
    /// Frames presented per second.
    FramesPerSecond,
    /// Milliseconds.
    Milliseconds,
    /// Events per second, such as page faults.
    PerSecond,
    /// A plain number.
    Count,
}

/// One value. `label` tells apart several instances: a core index, a volume, a sensor or an executable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    /// What was measured.
    pub metric: Metric,
    /// Tells apart several instances of the metric, such as a core index or a volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The measured value, in the unit of the metric.
    pub value: f64,
}

impl Reading {
    /// Returns `None` for a value that is not finite, so it can never reach storage.
    pub fn new(metric: Metric, label: Option<String>, value: f64) -> Option<Reading> {
        value.is_finite().then_some(Reading {
            metric,
            label,
            value,
        })
    }
}

/// Everything read in one tick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// When the tick happened.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The readings that were available. A reading that is unavailable is absent, never zero.
    pub readings: Vec<Reading>,
}

/// Summary that merges without error, because it keeps count and sum rather than a mean.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    /// How many values were summarised.
    pub count: u64,
    /// The sum of the values.
    pub sum: f64,
    /// The smallest value.
    pub min: f64,
    /// The largest value.
    pub max: f64,
}

impl Stats {
    /// The statistics of a single value.
    pub fn of(value: f64) -> Stats {
        Stats {
            count: 1,
            sum: value,
            min: value,
            max: value,
        }
    }

    /// Adds one value to the statistics.
    pub fn add(&mut self, value: f64) {
        self.merge(&Stats::of(value));
    }

    /// Adds the values another set of statistics summarises, as if they had all been added here.
    pub fn merge(&mut self, other: &Stats) {
        self.count += other.count;
        self.sum += other.sum;
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
    }

    /// The mean of the values, which is not a number when `count` is zero.
    pub fn mean(&self) -> f64 {
        self.sum / self.count as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metric_names_are_unique_and_round_trip() {
        for metric in Metric::ALL {
            assert_eq!(Metric::from_name(metric.name()), Some(*metric));
            assert_eq!(serde_json::to_value(metric).unwrap(), metric.name());
        }
    }
}
