//! From what the platform measured to the model's readings and per-program usage.

use std::collections::BTreeMap;

use crate::model::{Metric, ProcessUsage, Reading, Sample};
use hostspire_platform::{ProcessDetails, ProcessInfo, Quantity, Tick};
use time::OffsetDateTime;

use crate::collect::known;
use crate::collect::privacy::Redactor;

/// The metric the model names a quantity of the platform by. Every quantity has one, and a new
/// quantity does not compile until it has.
#[must_use]
pub fn metric_of(quantity: Quantity) -> Metric {
    match quantity {
        Quantity::CpuUtil => Metric::CpuUtil,
        Quantity::CpuCoreUtil => Metric::CpuCoreUtil,
        Quantity::CpuClock => Metric::CpuClock,
        Quantity::CpuCoreClock => Metric::CpuCoreClock,
        Quantity::CpuTemp => Metric::CpuTemp,
        Quantity::CpuPower => Metric::CpuPower,
        Quantity::CpuVoltage => Metric::CpuVoltage,
        Quantity::LoadAverage => Metric::LoadAverage,
        Quantity::MemUsed => Metric::MemUsed,
        Quantity::MemAvailable => Metric::MemAvailable,
        Quantity::SwapUsed => Metric::SwapUsed,
        Quantity::DiskRead => Metric::DiskRead,
        Quantity::DiskWrite => Metric::DiskWrite,
        Quantity::DiskFree => Metric::DiskFree,
        Quantity::DiskReadLatency => Metric::DiskReadLatency,
        Quantity::DiskWriteLatency => Metric::DiskWriteLatency,
        Quantity::DiskQueue => Metric::DiskQueue,
        Quantity::HardFaults => Metric::HardFaults,
        Quantity::PageReads => Metric::PageReads,
        Quantity::CompressedFaults => Metric::CompressedFaults,
        Quantity::DirectReclaims => Metric::DirectReclaims,
        Quantity::SwapIn => Metric::SwapIn,
        Quantity::SwapOut => Metric::SwapOut,
        Quantity::SwapCompressed => Metric::SwapCompressed,
        Quantity::SwapRatio => Metric::SwapRatio,
        Quantity::MemTmpfs => Metric::MemTmpfs,
        Quantity::MemShmem => Metric::MemShmem,
        Quantity::CpuStall => Metric::CpuStall,
        Quantity::DiskStall => Metric::DiskStall,
        Quantity::DiskStallFull => Metric::DiskStallFull,
        Quantity::MemStall => Metric::MemStall,
        Quantity::MemStallFull => Metric::MemStallFull,
        Quantity::CpuInterrupt => Metric::CpuInterrupt,
        Quantity::CpuDpc => Metric::CpuDpc,
        Quantity::CpuLimit => Metric::CpuLimit,
        Quantity::GpuMemShared => Metric::GpuMemShared,
        Quantity::GpuEngineUtil => Metric::GpuEngineUtil,
        Quantity::NetReceive => Metric::NetReceive,
        Quantity::NetSend => Metric::NetSend,
        Quantity::GpuUtil => Metric::GpuUtil,
        Quantity::GpuMemUsed => Metric::GpuMemUsed,
        Quantity::GpuMemEvicted => Metric::GpuMemEvicted,
        Quantity::GpuMemUtil => Metric::GpuMemUtil,
        Quantity::GpuTemp => Metric::GpuTemp,
        Quantity::GpuHotspotTemp => Metric::GpuHotspotTemp,
        Quantity::GpuMemTemp => Metric::GpuMemTemp,
        Quantity::GpuPower => Metric::GpuPower,
        Quantity::GpuPowerLimit => Metric::GpuPowerLimit,
        Quantity::GpuVoltage => Metric::GpuVoltage,
        Quantity::GpuClock => Metric::GpuClock,
        Quantity::GpuMemClock => Metric::GpuMemClock,
        Quantity::GpuFan => Metric::GpuFan,
        Quantity::SensorTemp => Metric::SensorTemp,
        Quantity::SensorFan => Metric::SensorFan,
        Quantity::BatteryCharge => Metric::BatteryCharge,
        Quantity::BatteryPower => Metric::BatteryPower,
        Quantity::Fps => Metric::FrameRate,
    }
}

/// The readings of a tick as the model's sample taken at `at`. What the platform could not read
/// is not there: nothing is defaulted. Labels lose the names of the user and of the machine.
#[must_use]
pub fn sample(tick: &Tick, at: OffsetDateTime, redactor: &Redactor) -> Sample {
    Sample {
        at,
        readings: tick
            .observations
            .iter()
            .filter_map(|observation| {
                Reading::new(
                    metric_of(observation.quantity),
                    observation
                        .label
                        .as_deref()
                        .map(|label| redactor.names(label)),
                    observation.value,
                )
            })
            .collect(),
    }
}

/// The details of a program that were read, each under its metric.
pub(in crate::collect) fn details(details: &ProcessDetails) -> impl Iterator<Item = (Metric, f64)> {
    [
        (
            Metric::ProcessSwap,
            details.swap_bytes.map(|bytes| bytes as f64),
        ),
        (Metric::ProcessFaults, details.major_faults),
        (
            Metric::ProcessGpuMem,
            details.gpu_memory_bytes.map(|bytes| bytes as f64),
        ),
        (Metric::ProcessDiskRead, details.disk_read),
        (Metric::ProcessDiskWrite, details.disk_write),
        (Metric::ProcessIoRead, details.io_read),
        (Metric::ProcessIoWrite, details.io_write),
    ]
    .into_iter()
    .filter_map(|(metric, value)| Some((metric, value?)))
}

/// What the processes of one executable use together.
#[derive(Default)]
struct Total {
    processes: u32,
    cpu: Option<f64>,
    memory: u64,
    gpu: Option<f64>,
    details: ProcessDetails,
}

impl Total {
    /// The memory it holds, wherever that is: a program that was moved to the swap still fills it.
    fn footprint(&self) -> f64 {
        self.memory
            .saturating_add(self.details.swap_bytes.unwrap_or(0)) as f64
    }

    /// What it moves with the disks or, on a system that does not tell that apart, with everything.
    fn traffic(&self) -> f64 {
        let details = &self.details;
        match (details.disk_read, details.disk_write) {
            (None, None) => details.io_read.unwrap_or(0.0) + details.io_write.unwrap_or(0.0),
            (read, write) => read.unwrap_or(0.0) + write.unwrap_or(0.0),
        }
    }
}

fn add(total: Option<f64>, value: Option<f64>) -> Option<f64> {
    match (total, value) {
        (Some(a), Some(b)) => Some(a + b),
        (a, b) => a.or(b),
    }
}

/// Adds the `limit` biggest of `ranked` that use anything and are not chosen yet.
fn choose<'a>(chosen: &mut Vec<&'a String>, limit: usize, mut ranked: Vec<(&'a String, f64)>) {
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    for (name, value) in ranked.into_iter().take(limit) {
        if value > 0.0 && !chosen.contains(&name) {
            chosen.push(name);
        }
    }
}

/// The executables that use the most CPU, memory, GPU or disk, each with the sum over its processes.
///
/// The `limit` biggest users of each of the four are kept, so at most four times `limit`
/// entries come back, the biggest CPU users first. The swap counts as memory. Windows does not say
/// how much a program uses the disks, so there it is everything that the program reads and writes. An executable whose CPU use was not measured
/// (the first tick, or a process the system would not tell about) is left out, because the
/// model has no way to say "unknown" for it. Only file names leave: never a path or a command
/// line.
#[must_use]
pub fn top_usage(
    processes: &[ProcessInfo],
    limit: usize,
    redactor: &Redactor,
) -> Vec<ProcessUsage> {
    let mut totals: BTreeMap<String, Total> = BTreeMap::new();
    for process in processes {
        let name = match &process.exe {
            Some(exe) => known::stem(exe),
            None => known::plain(&process.name),
        };
        if name.is_empty() {
            continue;
        }
        let total = totals.entry(name).or_default();
        total.processes += 1;
        total.cpu = add(total.cpu, process.cpu_percent);
        total.memory = total.memory.saturating_add(process.memory_bytes);
        total.gpu = add(total.gpu, process.gpu_percent);
        total.details = total.details.and(process.details);
    }
    let measured: Vec<(&String, &Total)> = totals
        .iter()
        .filter(|(_, total)| total.cpu.is_some())
        .collect();

    let mut chosen: Vec<&String> = Vec::new();
    choose(
        &mut chosen,
        limit,
        measured
            .iter()
            .map(|(name, total)| (*name, total.cpu.unwrap_or(0.0)))
            .collect(),
    );
    choose(
        &mut chosen,
        limit,
        measured
            .iter()
            .map(|(name, total)| (*name, total.footprint()))
            .collect(),
    );
    choose(
        &mut chosen,
        limit,
        measured
            .iter()
            .map(|(name, total)| (*name, total.traffic()))
            .collect(),
    );
    choose(
        &mut chosen,
        limit,
        measured
            .iter()
            .map(|(name, total)| (*name, total.gpu.unwrap_or(0.0)))
            .collect(),
    );

    let mut usage: Vec<ProcessUsage> = chosen
        .into_iter()
        .filter_map(|name| {
            let total = totals.get(name)?;
            Some(ProcessUsage {
                executable: redactor.names(name),
                processes: total.processes,
                cpu_percent: total.cpu?,
                memory_bytes: total.memory,
                gpu_percent: total.gpu,
                details: details(&total.details).collect(),
            })
        })
        .collect();
    usage.sort_by(|a, b| {
        b.cpu_percent
            .total_cmp(&a.cpu_percent)
            .then_with(|| a.executable.cmp(&b.executable))
    });
    usage
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use hostspire_platform::Observation;

    use super::*;

    fn process(
        pid: u32,
        exe: &str,
        cpu: Option<f64>,
        memory: u64,
        gpu: Option<f64>,
    ) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent: None,
            name: exe.rsplit(['/', '\\']).next().unwrap_or(exe).to_owned(),
            exe: Some(PathBuf::from(exe)),
            cwd: Some(PathBuf::from("/home/private/project")),
            started_at: None,
            cpu_percent: cpu,
            memory_bytes: memory,
            gpu_percent: gpu,
            details: ProcessDetails::default(),
        }
    }

    // Mistake caught: a reading that the platform could not take turning into zero, an
    // observation that is not finite reaching the model, or a quantity mapped to the wrong metric
    // (the frame rate, which is named differently on both sides).
    #[test]
    fn readings_are_mapped_and_missing_ones_stay_missing() {
        let tick = Tick {
            elapsed: None,
            observations: vec![
                Observation::new(Quantity::Fps, None, 60.0).expect("finite"),
                Observation::new(Quantity::GpuTemp, Some("gpu0".to_owned()), 55.0).expect("finite"),
            ],
            processes: Vec::new(),
            foreground: None,
            logical_cores: 8,
            sources: Vec::new(),
        };
        let taken = OffsetDateTime::UNIX_EPOCH;
        let sample = sample(&tick, taken, &Redactor::default());
        assert_eq!(sample.at, taken);
        let metrics: Vec<Metric> = sample
            .readings
            .iter()
            .map(|reading| reading.metric)
            .collect();
        assert_eq!(metrics, vec![Metric::FrameRate, Metric::GpuTemp]);
        assert_eq!(sample.readings[1].label.as_deref(), Some("gpu0"));
        assert!(
            sample
                .readings
                .iter()
                .all(|reading| reading.metric != Metric::CpuTemp),
            "nothing is invented for a source that is absent"
        );
    }

    // Mistake caught: a program that was moved to the swap missing from the biggest users of memory,
    // although it is what fills it, or a detail that nobody could read shown as a zero.
    #[test]
    fn a_program_in_the_swap_is_a_big_user_of_memory_and_unread_details_stay_absent() {
        let mut swapped = process(1, "/usr/bin/swapped", Some(0.0), 10, None);
        swapped.details.swap_bytes = Some(5000);
        let mut twin = process(2, "/usr/bin/swapped", Some(0.0), 10, None);
        twin.details.swap_bytes = Some(1000);
        let processes = [
            swapped,
            twin,
            process(3, "/usr/bin/resident", Some(0.0), 4000, None),
        ];
        let usage = top_usage(&processes, 1, &Redactor::default());
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].executable, "swapped");
        assert_eq!(usage[0].details, [(Metric::ProcessSwap, 6000.0)]);
    }

    // Mistake caught: the processes of one executable listed one by one, an executable whose
    // CPU was not measured shown with zero, the executables that matter dropped because of the
    // order they came in, or paths leaving with the names.
    #[test]
    fn usage_is_summed_by_executable_and_leaves_out_what_was_not_measured() {
        let processes = vec![
            process(1, r"C:\Apps\Browser\browser.exe", Some(3.0), 400, None),
            process(
                2,
                r"C:\Apps\Browser\browser.exe",
                Some(2.0),
                600,
                Some(10.0),
            ),
            process(3, r"C:\Apps\Game\game.exe", Some(20.0), 3000, Some(80.0)),
            process(4, "/usr/bin/idle", Some(0.0), 10, None),
            process(5, r"C:\Apps\New\new.exe", None, 900_000, None),
        ];
        let usage = top_usage(&processes, 2, &Redactor::default());
        let names: Vec<&str> = usage
            .iter()
            .map(|entry| entry.executable.as_str())
            .collect();
        assert_eq!(names, vec!["game", "browser"]);
        assert_eq!(usage[1].processes, 2);
        assert_eq!(usage[1].cpu_percent, 5.0);
        assert_eq!(usage[1].memory_bytes, 1000);
        assert_eq!(usage[1].gpu_percent, Some(10.0));
        assert_eq!(usage[0].gpu_percent, Some(80.0));
        assert!(
            usage
                .iter()
                .all(|entry| !entry.executable.contains(['/', '\\']))
        );
    }
}
