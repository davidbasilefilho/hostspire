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
    /// How often pages had to be read from a disk, each second: the paging reads of Windows, those of
    /// files through the cache included, and the major faults of Linux. The two do not compare.
    HardFaults => "mem.faults.hard", PerSecond;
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
    /// Graphics processor temperature.
    GpuTemp => "gpu.temp", Celsius;
    /// Hottest point of the graphics processor.
    GpuHotspotTemp => "gpu.temp.hotspot", Celsius;
    /// Video memory temperature.
    GpuMemTemp => "gpu.temp.mem", Celsius;
    /// Graphics card power draw.
    GpuPower => "gpu.power", Watts;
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
    /// Frames that the display is given each second while a game is in the foreground, those that
    /// the game or the graphics driver generated included.
    FrameRate => "app.fps", FramesPerSecond;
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
