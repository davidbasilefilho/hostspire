//! The counters of the kernel that explain a stutter: the time disks take and their queue from
//! `/proc/diskstats`, the time in interrupts and soft interrupts from `/proc/stat`, the energy of
//! the processor from its counter, and what an AMD graphics card says of its memory in sysfs.
//!
//! The kernel counts from boot, so each source keeps the counts of the tick before and reports
//! what happened between the two; the first tick has no reading. Parsing and arithmetic are apart
//! from the reading of the files, and every source takes the root directory, so that fixtures
//! test them on any system.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::source::{Context, Source};
use crate::types::{Observation, Quantity, SourceStatus};

/// What one block device has done since boot, from a line of `/proc/diskstats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DiskCounters {
    reads: u64,
    read_ms: u64,
    writes: u64,
    write_ms: u64,
    /// Milliseconds spent on requests in flight, each one counted for as many requests as were
    /// waiting then: its growth over time is the mean queue.
    queue_ms: u64,
}

/// The devices of `/proc/diskstats` by name. A line without the fields of a whole device, which
/// the partitions of old kernels are, is skipped.
pub(crate) fn parse_diskstats(text: &str) -> BTreeMap<String, DiskCounters> {
    let mut devices = BTreeMap::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(_major), Some(_minor), Some(name)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        // Reads, merged, sectors read, ms reading; writes, merged, sectors written, ms writing;
        // in flight, ms doing I/O, weighted ms doing I/O.
        let numbers: Vec<u64> = fields.map_while(|field| field.parse().ok()).collect();
        let &[
            reads,
            _,
            _,
            read_ms,
            writes,
            _,
            _,
            write_ms,
            _,
            _,
            queue_ms,
            ..,
        ] = numbers.as_slice()
        else {
            continue;
        };
        devices.insert(
            name.to_owned(),
            DiskCounters {
                reads,
                read_ms,
                writes,
                write_ms,
                queue_ms,
            },
        );
    }
    devices
}

/// Whether a device of `/proc/diskstats` is a whole physical disk. Partitions, and the virtual
/// devices stacked on disks (loop, device mapper, RAID, compressed RAM), move the traffic of a
/// disk again, so counting them would count it twice. A physical disk has a `device` entry in
/// sysfs and a partition or a virtual device has none.
fn is_physical_disk(root: &Path, name: &str) -> bool {
    root.join("sys/block").join(name).join("device").exists()
}

/// What the disks did between two readings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DiskRates {
    /// Milliseconds a read took, on average. `None` when nothing was read.
    pub read_latency_ms: Option<f64>,
    /// Milliseconds a write took, on average. `None` when nothing was written.
    pub write_latency_ms: Option<f64>,
    /// Requests waiting or served, on average over the time.
    pub queue: f64,
}

/// The latency and the queue of all disks together between two readings, `seconds` apart.
///
/// The latency is that of the average operation, not the average of the disks, so that a disk
/// that did one slow read does not weigh as much as one that did a thousand. The queue is the sum
/// of the queues. A disk that is in only one of the readings, or whose counts went down (the
/// device was reset), is left out. `None` when no disk is in both or no time passed.
pub(crate) fn disk_rates(
    previous: &BTreeMap<String, DiskCounters>,
    current: &BTreeMap<String, DiskCounters>,
    seconds: f64,
) -> Option<DiskRates> {
    if seconds <= 0.0 {
        return None;
    }
    let mut seen = false;
    let (mut reads, mut read_ms, mut writes, mut write_ms, mut queue_ms) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    for (name, now) in current {
        let Some(before) = previous.get(name) else {
            continue;
        };
        if now.reads < before.reads
            || now.read_ms < before.read_ms
            || now.writes < before.writes
            || now.write_ms < before.write_ms
            || now.queue_ms < before.queue_ms
        {
            continue;
        }
        seen = true;
        reads = reads.saturating_add(now.reads - before.reads);
        read_ms = read_ms.saturating_add(now.read_ms - before.read_ms);
        writes = writes.saturating_add(now.writes - before.writes);
        write_ms = write_ms.saturating_add(now.write_ms - before.write_ms);
        queue_ms = queue_ms.saturating_add(now.queue_ms - before.queue_ms);
    }
    seen.then(|| DiskRates {
        read_latency_ms: (reads > 0).then(|| read_ms as f64 / reads as f64),
        write_latency_ms: (writes > 0).then(|| write_ms as f64 / writes as f64),
        queue: queue_ms as f64 / (seconds * 1000.0),
    })
}

const DISKS: &[Quantity] = &[
    Quantity::DiskReadLatency,
    Quantity::DiskWriteLatency,
    Quantity::DiskQueue,
];

/// Disk latency and queue from `/proc/diskstats`.
pub(crate) struct Disks {
    root: PathBuf,
    last: Option<(Instant, BTreeMap<String, DiskCounters>)>,
    /// Whether each device seen so far is a physical disk, so that sysfs is asked once for each.
    physical: BTreeMap<String, bool>,
}

impl Disks {
    pub(crate) fn new(root: PathBuf) -> Disks {
        Disks {
            root,
            last: None,
            physical: BTreeMap::new(),
        }
    }
}

impl Source for Disks {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        const NAME: &str = "linux.diskstats";
        let Ok(text) = fs::read_to_string(self.root.join("proc/diskstats")) else {
            return SourceStatus::unavailable(NAME, DISKS, "the kernel lists no disk statistics");
        };
        let listed = parse_diskstats(&text);
        // A name that is gone can come back as another device.
        self.physical.retain(|name, _| listed.contains_key(name));
        let current: BTreeMap<String, DiskCounters> = listed
            .into_iter()
            .filter(|(name, _)| match self.physical.get(name) {
                Some(physical) => *physical,
                None => {
                    let physical = is_physical_disk(&self.root, name);
                    self.physical.insert(name.clone(), physical);
                    physical
                }
            })
            .collect();
        if current.is_empty() {
            return SourceStatus::unavailable(NAME, DISKS, "the kernel lists no physical disk");
        }
        let now = Instant::now();
        if let Some((then, previous)) = &self.last
            && let Some(rates) =
                disk_rates(previous, &current, now.duration_since(*then).as_secs_f64())
        {
            out.extend(
                rates
                    .read_latency_ms
                    .and_then(|ms| Observation::new(Quantity::DiskReadLatency, None, ms)),
            );
            out.extend(
                rates
                    .write_latency_ms
                    .and_then(|ms| Observation::new(Quantity::DiskWriteLatency, None, ms)),
            );
            out.extend(Observation::new(Quantity::DiskQueue, None, rates.queue));
        }
        self.last = Some((now, current));
        SourceStatus::working(NAME, DISKS)
    }
}

/// The time of all processors since boot, in the ticks of the kernel, from the first line of
/// `/proc/stat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CpuTimes {
    interrupt: u64,
    soft_interrupt: u64,
    /// Every state a processor can be in. The guest times are not added: the kernel counts them
    /// in the user times already.
    total: u64,
}

/// The times of the `cpu` line of `/proc/stat`: user, nice, system, idle, iowait, irq, softirq
/// and, from kernel 2.6.11, steal. `None` when the line is missing or ends before softirq.
pub(crate) fn parse_cpu_times(text: &str) -> Option<CpuTimes> {
    let line = text
        .lines()
        .find(|line| line.split_whitespace().next() == Some("cpu"))?;
    let ticks: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .map_while(|field| field.parse().ok())
        .collect();
    if ticks.len() < 7 {
        return None;
    }
    Some(CpuTimes {
        interrupt: ticks[5],
        soft_interrupt: ticks[6],
        total: ticks.iter().take(8).sum(),
    })
}

/// The shares of the time between two readings that were spent in interrupts and in soft
/// interrupts, in percent. `None` when no time passed or a count went down.
pub(crate) fn interrupt_shares(before: CpuTimes, now: CpuTimes) -> Option<(f64, f64)> {
    let total = now
        .total
        .checked_sub(before.total)
        .filter(|total| *total > 0)?;
    let interrupt = now.interrupt.checked_sub(before.interrupt)?;
    let soft = now.soft_interrupt.checked_sub(before.soft_interrupt)?;
    let share = |ticks: u64| ticks as f64 * 100.0 / total as f64;
    Some((share(interrupt), share(soft)))
}

const INTERRUPTS: &[Quantity] = &[Quantity::CpuInterrupt, Quantity::CpuDpc];

/// The time in interrupts and soft interrupts from `/proc/stat`. Windows calls the second
/// deferred procedure calls, which is the same work done after the interrupt.
pub(crate) struct Interrupts {
    root: PathBuf,
    last: Option<CpuTimes>,
}

impl Interrupts {
    pub(crate) fn new(root: PathBuf) -> Interrupts {
        Interrupts { root, last: None }
    }
}

impl Source for Interrupts {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        const NAME: &str = "linux.stat";
        let Some(now) = fs::read_to_string(self.root.join("proc/stat"))
            .ok()
            .and_then(|text| parse_cpu_times(&text))
        else {
            return SourceStatus::unavailable(
                NAME,
                INTERRUPTS,
                "the kernel gives no interrupt times",
            );
        };
        if let Some((interrupt, soft)) = self.last.and_then(|before| interrupt_shares(before, now))
        {
            out.extend(Observation::new(Quantity::CpuInterrupt, None, interrupt));
            out.extend(Observation::new(Quantity::CpuDpc, None, soft));
        }
        self.last = Some(now);
        SourceStatus::working(NAME, INTERRUPTS)
    }
}

/// The graphics cards (`card0`, `card1`), in the order of their names, without their connectors
/// (`card0-DP-1`) and render nodes (`renderD128`), which are the same device again.
fn cards(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root.join("sys/class/drm")) else {
        return Vec::new();
    };
    let mut cards: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .strip_prefix("card")
                .is_some_and(|number| {
                    !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
                })
        })
        .map(|entry| entry.path())
        .collect();
    cards.sort();
    cards
}

/// The system memory, in bytes, that the AMD graphics cards use, summed. The driver calls it the
/// GTT: pages of ordinary memory that the card reads and writes. `None` when no card says.
pub(crate) fn read_shared_memory(root: &Path) -> Option<f64> {
    cards(root)
        .iter()
        .filter_map(|card| super::read_number(&card.join("device/mem_info_gtt_used")))
        .filter(|bytes| *bytes >= 0.0)
        .reduce(|sum, bytes| sum + bytes)
}

const SHARED_MEMORY: &[Quantity] = &[Quantity::GpuMemShared];

/// Shared video memory from the files of the `amdgpu` driver.
pub(crate) struct SharedMemory {
    root: PathBuf,
}

impl SharedMemory {
    pub(crate) fn new(root: PathBuf) -> SharedMemory {
        SharedMemory { root }
    }
}

impl Source for SharedMemory {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        const NAME: &str = "linux.amdgpu.shared-memory";
        match read_shared_memory(&self.root) {
            Some(bytes) => {
                out.extend(Observation::new(Quantity::GpuMemShared, None, bytes));
                SourceStatus::working(NAME, SHARED_MEMORY)
            }
            None => SourceStatus::unavailable(
                NAME,
                SHARED_MEMORY,
                "no AMD graphics card reports the system memory it uses; other drivers do not give it to a program",
            ),
        }
    }
}

const MEMORY_USE: &[Quantity] = &[Quantity::GpuMemUtil];

/// How busy the memory controller of each AMD graphics card is, from the files of its driver.
pub(crate) struct GpuMemoryUse {
    root: PathBuf,
}

impl GpuMemoryUse {
    pub(crate) fn new(root: PathBuf) -> GpuMemoryUse {
        GpuMemoryUse { root }
    }
}

impl Source for GpuMemoryUse {
    fn read(&mut self, context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        const NAME: &str = "linux.amdgpu.memory-use";
        let before = out.len();
        for card in cards(&self.root) {
            let device = card.join("device");
            let Some(percent) = super::read_number(&device.join("mem_busy_percent"))
                .filter(|percent| (0.0..=100.0).contains(percent))
            else {
                continue;
            };
            let label = super::label_gpu(&mut context.gpus, super::pci_bus(&device));
            out.extend(Observation::new(Quantity::GpuMemUtil, Some(label), percent));
        }
        if out.len() == before {
            return SourceStatus::unavailable(
                NAME,
                MEMORY_USE,
                "no AMD graphics card reports how busy its memory is; other drivers do not give it to a program",
            );
        }
        SourceStatus::working(NAME, MEMORY_USE)
    }
}

/// What the energy counter of one processor says: the microjoules since it last started over, and
/// how many it counts before it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Energy {
    microjoules: u64,
    range: u64,
}

/// The mean power, in watts, between two readings of the counters of all processors, `seconds`
/// apart. A counter that is lower than before started over once. `None` when no time passed or the
/// processors are not the same.
pub(crate) fn package_power(before: &[Energy], now: &[Energy], seconds: f64) -> Option<f64> {
    if seconds <= 0.0 || now.is_empty() || before.len() != now.len() {
        return None;
    }
    let microjoules: u64 = before
        .iter()
        .zip(now)
        .map(|(before, now)| {
            now.microjoules
                .checked_sub(before.microjoules)
                .unwrap_or_else(|| {
                    now.range
                        .saturating_sub(before.microjoules)
                        .saturating_add(now.microjoules)
                })
        })
        .fold(0, u64::saturating_add);
    Some(microjoules as f64 / 1_000_000.0 / seconds)
}

/// The energy counters of the processors, from `/sys/class/powercap`. Only the zones of a whole
/// processor are read (`intel-rapl:0`, whichever its maker), not those of its parts
/// (`intel-rapl:0:0`), whose energy is in it already.
///
/// # Errors
///
/// Why the processor gives none, for a person to read.
pub(crate) fn read_energy(root: &Path) -> Result<Vec<Energy>, &'static str> {
    const NONE: &str = "the kernel lists no energy counter for this processor";
    let mut zones: Vec<PathBuf> = fs::read_dir(root.join("sys/class/powercap"))
        .map_err(|_| NONE)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|zone| {
            super::read_trimmed(&zone.join("name")).is_some_and(|name| name.starts_with("package"))
        })
        .collect();
    zones.sort();
    if zones.is_empty() {
        return Err(NONE);
    }
    zones
        .iter()
        .map(|zone| {
            let number = |file: &str| super::read_trimmed(&zone.join(file))?.parse::<u64>().ok();
            Some(Energy {
                microjoules: number("energy_uj")?,
                range: number("max_energy_range_uj")?,
            })
        })
        .collect::<Option<Vec<Energy>>>()
        .ok_or("Linux lets only root read the energy counter of the processor")
}

const PACKAGE_POWER: &[Quantity] = &[Quantity::CpuPower];

/// The power of the processor from its energy counter, for the machines that let the person read
/// it. A sensor of `hwmon` that gives the power already goes first.
pub(crate) struct PackagePower {
    root: PathBuf,
    last: Option<(Instant, Vec<Energy>)>,
}

impl PackagePower {
    pub(crate) fn new(root: PathBuf) -> PackagePower {
        PackagePower { root, last: None }
    }
}

impl Source for PackagePower {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        const NAME: &str = "linux.rapl";
        if out
            .iter()
            .any(|reading| reading.quantity == Quantity::CpuPower)
        {
            return SourceStatus::working(NAME, &[]);
        }
        let energy = match read_energy(&self.root) {
            Ok(energy) => energy,
            Err(reason) => return SourceStatus::unavailable(NAME, PACKAGE_POWER, reason),
        };
        let now = Instant::now();
        if let Some((then, before)) = &self.last {
            out.extend(
                package_power(before, &energy, now.duration_since(*then).as_secs_f64())
                    .and_then(|watts| Observation::new(Quantity::CpuPower, None, watts)),
            );
        }
        self.last = Some((now, energy));
        SourceStatus::working(NAME, PACKAGE_POWER)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, relative: &str, text: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().expect("a file has a parent")).expect("create folders");
        fs::write(path, text).expect("write fixture");
    }

    fn disk(reads: u64, read_ms: u64, writes: u64, write_ms: u64, queue_ms: u64) -> DiskCounters {
        DiskCounters {
            reads,
            read_ms,
            writes,
            write_ms,
            queue_ms,
        }
    }

    fn named(entries: &[(&str, DiskCounters)]) -> BTreeMap<String, DiskCounters> {
        entries
            .iter()
            .map(|(name, counters)| ((*name).to_owned(), *counters))
            .collect()
    }

    // Mistake caught: the fields of /proc/diskstats read one place off (the merged requests taken
    // for the time spent, or the time in flight for the weighted time), which gives plausible
    // latencies that are wrong; or a short partition line of an old kernel reaching the sums.
    #[test]
    fn diskstats_lines_become_the_counts_of_their_fields() {
        let text = "\
 259       0 nvme0n1 1000 20 80000 5000 400 10 30000 2000 3 7000 9000 0 0 0 0 50 60
 259       1 nvme0n1p1 10 5 40
   7       0 loop0 1 0 2 3 4 0 6 7 0 8 9
";
        let devices = parse_diskstats(text);
        assert_eq!(devices["nvme0n1"], disk(1000, 5000, 400, 2000, 9000));
        assert_eq!(devices["loop0"], disk(1, 3, 4, 7, 9));
        assert!(!devices.contains_key("nvme0n1p1"));
    }

    // Mistake caught: partitions and stacked devices counted with the disk they sit on, which
    // doubles the queue, and a disk that has no `device` entry (a virtual one) counted as real.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn only_whole_physical_disks_are_counted() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(root, "sys/block/sda/device/vendor", "x");
        write(root, "sys/block/sda/sda1/start", "1");
        write(root, "sys/block/dm-0/dm/name", "x");
        write(root, "sys/block/loop0/loop/backing_file", "x");
        assert!(is_physical_disk(root, "sda"));
        assert!(!is_physical_disk(root, "sda1"));
        assert!(!is_physical_disk(root, "dm-0"));
        assert!(!is_physical_disk(root, "loop0"));
    }

    // Mistake caught: the mean of the disks' latencies instead of that of the operations (a disk
    // that read once, slowly, weighing as much as one that read a thousand times), the queue
    // averaged instead of added, the milliseconds of a time in flight taken as a count, and a
    // reset device or one that appeared adding its whole history to a tick.
    #[test]
    fn latency_is_that_of_the_average_operation_and_the_queue_is_summed() {
        let before = named(&[
            ("a", disk(0, 0, 0, 0, 0)),
            ("b", disk(0, 0, 0, 0, 0)),
            ("reset", disk(500, 500, 500, 500, 500)),
        ]);
        let now = named(&[
            ("a", disk(1000, 2000, 100, 1000, 500)),
            ("b", disk(1, 400, 0, 0, 1500)),
            ("reset", disk(1, 1, 1, 1, 1)),
            (
                "plugged",
                disk(9_000, 9_000_000, 9_000, 9_000_000, 9_000_000),
            ),
        ]);
        let rates = disk_rates(&before, &now, 2.0).expect("two disks in both readings");
        // (2000 + 400) ms over 1001 reads; 1000 ms over 100 writes; (500 + 1500) ms in two seconds.
        assert_eq!(rates.read_latency_ms, Some(2400.0 / 1001.0));
        assert_eq!(rates.write_latency_ms, Some(10.0));
        assert_eq!(rates.queue, 1.0);
    }

    // Mistake caught: a tick with no write reporting a write latency of zero, which pulls down
    // every average of a session, and a reading made of no time at all or of no disk in common.
    #[test]
    fn a_kind_of_operation_that_did_not_happen_has_no_latency_and_no_time_has_no_rates() {
        let before = named(&[("a", disk(10, 100, 10, 100, 100))]);
        let idle_writes = named(&[("a", disk(20, 300, 10, 100, 100))]);
        let rates = disk_rates(&before, &idle_writes, 1.0).expect("one disk");
        assert_eq!(rates.read_latency_ms, Some(20.0));
        assert_eq!(rates.write_latency_ms, None);
        assert_eq!(rates.queue, 0.0);
        assert_eq!(disk_rates(&before, &idle_writes, 0.0), None);
        assert_eq!(
            disk_rates(&before, &named(&[("b", disk(1, 1, 1, 1, 1))]), 1.0),
            None
        );
    }

    // Mistake caught: the per-processor lines (`cpu0`) read as the total, the guest times added to
    // the total a second time (the kernel counts them in the user times), and the order of irq and
    // softirq swapped, which would show the interrupt time as the deferred work.
    #[test]
    fn the_interrupt_times_come_from_the_total_line_and_leave_the_guests_out() {
        let text = "\
cpu0 1 1 1 1 1 1 1 0 0 0
cpu  100 0 50 800 10 30 10 0 500 500
intr 1
";
        assert_eq!(
            parse_cpu_times(text),
            Some(CpuTimes {
                interrupt: 30,
                soft_interrupt: 10,
                total: 1000
            })
        );
        assert_eq!(parse_cpu_times("cpu  1 2 3 4 5 6\n"), None);
        assert_eq!(parse_cpu_times("intr 1\n"), None);
        let old = parse_cpu_times("cpu  100 0 50 800 10 30 10\n").expect("seven fields are enough");
        assert_eq!(old.total, 1000);
    }

    // Mistake caught: the shares computed from the counts since boot instead of those between the
    // two readings, and a count that went down (a machine that resumed) reported as a share.
    #[test]
    fn the_shares_are_those_of_the_time_between_two_readings() {
        let before = CpuTimes {
            interrupt: 1_000,
            soft_interrupt: 2_000,
            total: 100_000,
        };
        let now = CpuTimes {
            interrupt: 1_010,
            soft_interrupt: 2_040,
            total: 100_400,
        };
        assert_eq!(interrupt_shares(before, now), Some((2.5, 10.0)));
        assert_eq!(interrupt_shares(now, before), None);
        assert_eq!(interrupt_shares(before, before), None);
    }

    // Mistake caught: the connectors and render nodes of a card counted as cards, which would add
    // its memory again, and a card of another driver, which has no such file, read as zero.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn shared_memory_adds_the_cards_that_report_it_and_only_the_cards() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        assert_eq!(read_shared_memory(root), None);
        write(
            root,
            "sys/class/drm/card0/device/mem_info_gtt_used",
            "1048576\n",
        );
        write(
            root,
            "sys/class/drm/card0-DP-1/device/mem_info_gtt_used",
            "1048576\n",
        );
        write(
            root,
            "sys/class/drm/renderD128/device/mem_info_gtt_used",
            "1048576\n",
        );
        write(
            root,
            "sys/class/drm/card1/device/mem_info_gtt_used",
            "2097152\n",
        );
        write(root, "sys/class/drm/card2/device/vendor", "0x8086\n");
        assert_eq!(read_shared_memory(root), Some(3_145_728.0));
    }

    // Mistake caught: a machine without the files reporting a reading of zero, or a source that
    // reports itself as working while the files are absent, so that nobody learns why.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_machine_without_the_files_says_so_instead_of_reporting_zero() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut context = Context::default();
        let mut out = Vec::new();
        let sources: Vec<Box<dyn Source>> = vec![
            Box::new(Disks::new(dir.path().to_owned())),
            Box::new(Interrupts::new(dir.path().to_owned())),
            Box::new(SharedMemory::new(dir.path().to_owned())),
        ];
        for mut source in sources {
            let status = source.read(&mut context, &mut out);
            assert!(matches!(
                status.state,
                crate::types::SourceState::Unavailable { .. }
            ));
        }
        assert!(out.is_empty());
    }

    // Mistake caught: the virtual devices on a disk counted with it by the source, or a kind of disk
    // remembered wrongly, so that the second tick has other disks than the first.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_disk_source_measures_the_physical_disks_from_the_second_tick_on() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(root, "sys/block/sda/device/vendor", "x");
        write(root, "sys/block/loop0/loop/backing_file", "x");
        let stats = |reads: u64, read_ms: u64| {
            format!(
                "8 0 sda {reads} 0 0 {read_ms} 0 0 0 0 0 0 0\n7 0 loop0 {reads} 0 0 9000000 0 0 0 0 0 0 0\n"
            )
        };
        let mut disks = Disks::new(root.to_owned());
        let mut context = Context::default();
        let mut out = Vec::new();
        write(root, "proc/diskstats", &stats(10, 100));
        disks.read(&mut context, &mut out);
        assert!(out.is_empty(), "nothing to measure from yet");
        write(root, "proc/diskstats", &stats(20, 130));
        std::thread::sleep(std::time::Duration::from_millis(20));
        disks.read(&mut context, &mut out);
        let latency: Vec<f64> = out
            .iter()
            .filter(|reading| reading.quantity == Quantity::DiskReadLatency)
            .map(|reading| reading.value)
            .collect();
        assert_eq!(latency, [3.0], "30 ms over 10 reads of the disk alone");
    }

    // Mistake caught: a counter that started over read as a drop (no power) or as an enormous one,
    // the millijoules or joules taken for microjoules, and a second processor left out.
    #[test]
    fn the_power_is_the_energy_of_all_processors_over_the_time() {
        let energy = |microjoules: u64| Energy {
            microjoules,
            range: 100_000_000,
        };
        assert_eq!(
            package_power(
                &[energy(0), energy(0)],
                &[energy(130_000_000), energy(20_000_000)],
                2.0
            ),
            Some(75.0)
        );
        assert_eq!(
            package_power(&[energy(90_000_000)], &[energy(10_000_000)], 2.0),
            Some(10.0)
        );
        assert_eq!(package_power(&[energy(1)], &[energy(2)], 0.0), None);
        assert_eq!(package_power(&[energy(1)], &[], 1.0), None);
    }

    // Mistake caught: the energy of a part of the processor added to that of the whole, and a
    // counter that only root may read reported as a machine that has none.
    #[test]
    // The folders of this file system have a colon in their name, which Windows does not allow.
    #[cfg(unix)]
    #[cfg_attr(miri, ignore)]
    fn only_whole_processors_are_read_and_a_closed_counter_says_so() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        assert!(read_energy(root).is_err_and(|reason| reason.contains("no energy counter")));
        write(root, "sys/class/powercap/intel-rapl:0/name", "package-0\n");
        write(root, "sys/class/powercap/intel-rapl:0:0/name", "core\n");
        write(root, "sys/class/powercap/intel-rapl:0:0/energy_uj", "5\n");
        // The file cannot be read here, as for a person who is not root.
        assert!(read_energy(root).is_err_and(|reason| reason.contains("root")));
        write(root, "sys/class/powercap/intel-rapl:0/energy_uj", "7\n");
        write(
            root,
            "sys/class/powercap/intel-rapl:0/max_energy_range_uj",
            "9\n",
        );
        assert_eq!(
            read_energy(root),
            Ok(vec![Energy {
                microjoules: 7,
                range: 9
            }])
        );
    }
}
