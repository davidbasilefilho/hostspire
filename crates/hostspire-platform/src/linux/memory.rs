//! Where the memory went and what bringing it back costs: page faults and swap from
//! `/proc/vmstat`, the swap that is kept compressed in memory (zram), and the files that live in
//! memory (tmpfs), which belong to no process.
//!
//! The kernel calls a fault major when the page was not in memory, also when it only had to be
//! unpacked from compressed memory. That takes some microseconds of the processor and a disk takes
//! up to milliseconds, so the two are told apart here.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::source::{Context, Source};
use crate::types::{Observation, Quantity, SourceStatus};

/// The bytes of a sector in the statistics of a block device, whatever its real sector size.
const SECTOR: u64 = 512;

/// What the memory manager has counted since boot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct MemoryCounts {
    /// Faults whose page was not in memory.
    major: u64,
    /// Pages brought back without a disk, from zram, from zswap or because they were all zeros.
    /// `None` when the machine has none of the three.
    unpacked: Option<u64>,
    /// Pages read from and written to the swap devices.
    swapped_in: Option<u64>,
    swapped_out: Option<u64>,
    /// Times that a program had to free memory before it was given some.
    direct_reclaims: Option<u64>,
}

/// The counts of `/proc/vmstat`, with `zram`, the pages that were read from the compressed swap.
/// `None` when the kernel counts no major faults.
pub(crate) fn parse_vmstat(text: &str, zram: Option<u64>) -> Option<MemoryCounts> {
    let mut major = None;
    let mut counts = MemoryCounts {
        unpacked: zram,
        ..MemoryCounts::default()
    };
    let add = |slot: &mut Option<u64>, value: u64| {
        *slot = Some(slot.unwrap_or(0).saturating_add(value));
    };
    for line in text.lines() {
        let Some((name, value)) = line.split_once(' ') else {
            continue;
        };
        let Ok(value) = value.trim().parse::<u64>() else {
            continue;
        };
        match name {
            "pgmajfault" => major = Some(value),
            "pswpin" => counts.swapped_in = Some(value),
            "pswpout" => counts.swapped_out = Some(value),
            // Pages from zswap, and pages of zeros, which no device holds.
            "zswpin" | "swpin_zero" => add(&mut counts.unpacked, value),
            // One line for each zone of the memory.
            _ if name.starts_with("allocstall") => add(&mut counts.direct_reclaims, value),
            _ => {}
        }
    }
    Some(MemoryCounts {
        major: major?,
        ..counts
    })
}

/// How often each thing happened between two readings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MemoryRates {
    /// Faults that waited for a disk, each second.
    pub hard: f64,
    /// Pages brought back from compressed memory, each second.
    pub compressed: Option<f64>,
    /// Pages read from and written to the swap, each second.
    pub swapped_in: Option<f64>,
    pub swapped_out: Option<f64>,
    /// Direct reclaims, each second.
    pub direct_reclaims: Option<f64>,
}

/// What happened each second between two readings, `seconds` apart. `None` when no time passed or
/// a count went down.
///
/// The kernel does not say which major faults were answered from memory, so the pages that were are
/// taken from the faults. One fault can bring back several pages, and a page can come back without
/// a fault, so the faults left are the fewest that a disk can have answered, never more than did.
pub(crate) fn memory_rates(
    before: &MemoryCounts,
    now: &MemoryCounts,
    seconds: f64,
) -> Option<MemoryRates> {
    if seconds <= 0.0 {
        return None;
    }
    let grown = |before: Option<u64>, now: Option<u64>| match (before, now) {
        (Some(before), Some(now)) => now.checked_sub(before).map(Some),
        // A swap device that appeared or went away: there is nothing to compare.
        _ => Some(None),
    };
    let major = now.major.checked_sub(before.major)?;
    let unpacked = grown(before.unpacked, now.unpacked)?;
    let rate = |count: u64| count as f64 / seconds;
    Some(MemoryRates {
        hard: rate(major.saturating_sub(unpacked.unwrap_or(0))),
        compressed: unpacked.map(rate),
        swapped_in: grown(before.swapped_in, now.swapped_in)?.map(rate),
        swapped_out: grown(before.swapped_out, now.swapped_out)?.map(rate),
        direct_reclaims: grown(before.direct_reclaims, now.direct_reclaims)?.map(rate),
    })
}

/// The zram devices that `/proc/swaps` lists, such as `zram0`. A zram device can hold a file system
/// instead, whose traffic is no swap.
pub(crate) fn parse_zram_swaps(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|line| line.split_whitespace().next()?.strip_prefix("/dev/"))
        .filter(|name| {
            name.strip_prefix("zram").is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
        .map(str::to_owned)
        .collect()
}

fn zram_swaps(root: &Path) -> BTreeSet<String> {
    fs::read_to_string(root.join("proc/swaps"))
        .map(|text| parse_zram_swaps(&text))
        .unwrap_or_default()
}

/// The numbers of a file of a block device, in order.
fn device_numbers(root: &Path, device: &str, file: &str) -> Vec<u64> {
    fs::read_to_string(root.join("sys/block").join(device).join(file))
        .map(|text| {
            text.split_whitespace()
                .map_while(|field| field.parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// The pages read from the compressed swap since boot, from the third number of the `stat` file of
/// its devices, the sectors read. `None` when no swap is compressed.
fn pages_from_zram(root: &Path, page: u64) -> Option<u64> {
    zram_swaps(root)
        .iter()
        .filter_map(|device| device_numbers(root, device, "stat").get(2).copied())
        .reduce(u64::saturating_add)
        .map(|sectors| sectors.saturating_mul(SECTOR) / page)
}

/// The bytes of one page of memory.
#[cfg(target_os = "linux")]
fn page_size() -> u64 {
    u64::try_from(rustix::param::page_size())
        .unwrap_or(4096)
        .max(1)
}

#[cfg(not(target_os = "linux"))]
fn page_size() -> u64 {
    4096
}

const PAGING: &[Quantity] = &[
    Quantity::HardFaults,
    Quantity::CompressedFaults,
    Quantity::SwapIn,
    Quantity::SwapOut,
    Quantity::DirectReclaims,
];

/// Page faults, swap traffic and direct reclaims, each second, from `/proc/vmstat`.
pub(crate) struct Paging {
    root: PathBuf,
    page: u64,
    last: Option<(Instant, MemoryCounts)>,
}

impl Paging {
    pub(crate) fn new(root: PathBuf) -> Paging {
        Paging {
            root,
            page: page_size(),
            last: None,
        }
    }
}

impl Source for Paging {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        const NAME: &str = "linux.vmstat";
        // Read before the faults: a page that comes back in between is then counted as a fault of
        // the disk in this tick and taken back in the next, instead of hiding one that was.
        let zram = pages_from_zram(&self.root, self.page);
        let Some(counts) = fs::read_to_string(self.root.join("proc/vmstat"))
            .ok()
            .and_then(|text| parse_vmstat(&text, zram))
        else {
            return SourceStatus::unavailable(
                NAME,
                PAGING,
                "the kernel counts no major page faults",
            );
        };
        let now = Instant::now();
        if let Some((then, before)) = &self.last
            && let Some(rates) =
                memory_rates(before, &counts, now.duration_since(*then).as_secs_f64())
        {
            let bytes = |pages: Option<f64>| pages.map(|pages| pages * self.page as f64);
            for (quantity, value) in [
                (Quantity::HardFaults, Some(rates.hard)),
                (Quantity::CompressedFaults, rates.compressed),
                (Quantity::SwapIn, bytes(rates.swapped_in)),
                (Quantity::SwapOut, bytes(rates.swapped_out)),
                (Quantity::DirectReclaims, rates.direct_reclaims),
            ] {
                out.extend(value.and_then(|value| Observation::new(quantity, None, value)));
            }
        }
        self.last = Some((now, counts));
        SourceStatus::working(NAME, PAGING)
    }
}

const COMPRESSED: &[Quantity] = &[Quantity::SwapCompressed, Quantity::SwapRatio];

/// The memory that the compressed swap takes, and how many bytes of the swap fit in one of them,
/// from the `mm_stat` files of its zram devices: the size of what they hold, its size compressed
/// and the memory in use for it. The ratio is absent while they hold nothing. `None` when no swap is
/// compressed.
pub(crate) fn read_compressed(root: &Path) -> Option<(f64, Option<f64>)> {
    let (held, used) = zram_swaps(root)
        .iter()
        .filter_map(|device| {
            let numbers = device_numbers(root, device, "mm_stat");
            Some((*numbers.first()?, *numbers.get(2)?))
        })
        .reduce(|a, b| (a.0.saturating_add(b.0), a.1.saturating_add(b.1)))?;
    let ratio = (held > 0 && used > 0).then(|| held as f64 / used as f64);
    Some((used as f64, ratio))
}

/// The swap that is kept compressed in memory.
pub(crate) struct CompressedSwap {
    root: PathBuf,
}

impl CompressedSwap {
    pub(crate) fn new(root: PathBuf) -> CompressedSwap {
        CompressedSwap { root }
    }
}

impl Source for CompressedSwap {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        const NAME: &str = "linux.zram";
        let Some((used, ratio)) = read_compressed(&self.root) else {
            return SourceStatus::unavailable(
                NAME,
                COMPRESSED,
                "this machine keeps no swap compressed in memory (zram)",
            );
        };
        out.extend(Observation::new(Quantity::SwapCompressed, None, used));
        out.extend(ratio.and_then(|ratio| Observation::new(Quantity::SwapRatio, None, ratio)));
        SourceStatus::working(NAME, COMPRESSED)
    }
}

/// The bytes of the `Shmem` line of `/proc/meminfo`.
pub(crate) fn parse_shmem(text: &str) -> Option<f64> {
    let kibibytes: f64 = text
        .lines()
        .find_map(|line| line.strip_prefix("Shmem:"))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse()
        .ok()?;
    Some(kibibytes * 1024.0)
}

/// Where the file systems in memory are mounted, from `/proc/self/mountinfo`, each file system
/// once: one that is mounted in several places has the same device number in all of them.
pub(crate) fn parse_tmpfs_mounts(text: &str) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    text.lines()
        .filter_map(|line| {
            let (mount, file_system) = line.split_once(" - ")?;
            if file_system.split_whitespace().next()? != "tmpfs" {
                return None;
            }
            let mut fields = mount.split_whitespace().skip(2);
            let device = fields.next()?;
            let place = fields.nth(1)?;
            seen.insert(device.to_owned())
                .then(|| PathBuf::from(unescape(place)))
        })
        .collect()
}

/// A path of `mountinfo`, where the kernel writes a space, a tab, a line end and a backslash as
/// three octal digits.
fn unescape(text: &str) -> String {
    text.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

/// The bytes that the files of the file system in memory mounted at `place` take. `None` when it
/// cannot be asked, has no limit (the kernel then says nothing) or is hidden by another mounted
/// over it.
#[cfg(target_os = "linux")]
fn used_bytes(place: &Path) -> Option<u64> {
    /// What the kernel answers for a tmpfs.
    const TMPFS_MAGIC: u64 = 0x0102_1994;
    let answer = rustix::fs::statfs(place).ok()?;
    if answer.f_type as u64 != TMPFS_MAGIC || answer.f_blocks == 0 {
        return None;
    }
    let block = u64::try_from(answer.f_bsize).ok()?;
    Some(
        answer
            .f_blocks
            .saturating_sub(answer.f_bfree)
            .saturating_mul(block),
    )
}

#[cfg(not(target_os = "linux"))]
fn used_bytes(_place: &Path) -> Option<u64> {
    None
}

const FILES_IN_MEMORY: &[Quantity] = &[Quantity::MemTmpfs, Quantity::MemShmem];

/// The memory of files kept in memory. The size of the files counts what of them is in the swap,
/// and the shared memory only what is in memory now, so the first can be far larger.
pub(crate) struct FilesInMemory {
    root: PathBuf,
}

impl FilesInMemory {
    pub(crate) fn new(root: PathBuf) -> FilesInMemory {
        FilesInMemory { root }
    }
}

impl Source for FilesInMemory {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        const NAME: &str = "linux.tmpfs";
        let shared = fs::read_to_string(self.root.join("proc/meminfo"))
            .ok()
            .and_then(|text| parse_shmem(&text));
        let files = fs::read_to_string(self.root.join("proc/self/mountinfo"))
            .ok()
            .and_then(|text| {
                parse_tmpfs_mounts(&text)
                    .iter()
                    .filter_map(|place| used_bytes(place))
                    .reduce(u64::saturating_add)
            });
        let read: Vec<Observation> = [
            (Quantity::MemTmpfs, files.map(|bytes| bytes as f64)),
            (Quantity::MemShmem, shared),
        ]
        .into_iter()
        .filter_map(|(quantity, value)| Observation::new(quantity, None, value?))
        .collect();
        if read.is_empty() {
            return SourceStatus::unavailable(
                NAME,
                FILES_IN_MEMORY,
                "the kernel says neither how much memory is shared nor which file systems are in memory",
            );
        }
        let found: Vec<Quantity> = read.iter().map(|reading| reading.quantity).collect();
        out.extend(read);
        SourceStatus::working(NAME, &found)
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

    // Mistake caught: the minor faults (`pgfault`) or a line that only begins with a name read as
    // the count of that name, one zone taken for all of the direct reclaims, or a kernel without
    // the newer counts reported as one where nothing came back from compressed memory.
    #[test]
    fn the_counts_are_those_of_the_lines_with_their_names() {
        let text = "\
pgfault 900
pgmajfault 42
pgmajfault_other 7
pswpin 30
pswpout 60
allocstall_normal 5
allocstall_movable 6
swpin_zero 4
zswpin 3
";
        assert_eq!(
            parse_vmstat(text, Some(20)),
            Some(MemoryCounts {
                major: 42,
                unpacked: Some(27),
                swapped_in: Some(30),
                swapped_out: Some(60),
                direct_reclaims: Some(11),
            })
        );
        let old = parse_vmstat("pgmajfault 42\n", None).expect("major faults are enough");
        assert_eq!(old.unpacked, None);
        assert_eq!(parse_vmstat("pgfault 900\n", None), None);
        assert_eq!(parse_vmstat("pgmajfault many\n", None), None);
    }

    // Mistake caught: a page unpacked from compressed memory shown as a wait for the disk (the
    // kernel calls both major faults), a machine whose swap is on a disk losing those that did wait,
    // and pages that came back without a fault turning the count negative.
    #[test]
    fn faults_answered_by_compressed_memory_are_not_those_of_the_disk() {
        let counts = |major: u64, unpacked: Option<u64>| MemoryCounts {
            major,
            unpacked,
            ..MemoryCounts::default()
        };
        let rates = |before: MemoryCounts, now: MemoryCounts| {
            memory_rates(&before, &now, 2.0).map(|rates| (rates.hard, rates.compressed))
        };
        assert_eq!(
            rates(counts(100, Some(1_000)), counts(1_100, Some(1_900))),
            Some((50.0, Some(450.0)))
        );
        assert_eq!(
            rates(counts(100, None), counts(1_100, None)),
            Some((500.0, None))
        );
        assert_eq!(
            rates(counts(100, Some(0)), counts(110, Some(40))),
            Some((0.0, Some(20.0)))
        );
        assert_eq!(rates(counts(100, None), counts(99, None)), None);
        assert_eq!(memory_rates(&counts(1, None), &counts(2, None), 0.0), None);
    }

    // Mistake caught: the traffic of a zram device that holds a file system taken for swap, the
    // reads or the milliseconds of a device taken for its sectors, and the size of what is held
    // reported as the memory it takes.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn only_the_zram_devices_that_hold_the_swap_count() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        assert_eq!(pages_from_zram(root, 4096), None);
        assert_eq!(read_compressed(root), None);
        write(
            root,
            "proc/swaps",
            "Filename Type Size Used Priority\n/dev/zram0 partition 100 10 100\n/dev/sda2 partition 100 0 -2\n",
        );
        write(
            root,
            "sys/block/zram0/stat",
            "11 0 800 63 7 0 56 32 0 1 2\n",
        );
        write(
            root,
            "sys/block/zram0/mm_stat",
            "3000 900 1000 0 4000 5 6 7 8\n",
        );
        write(
            root,
            "sys/block/zram1/stat",
            "99 0 9999 63 7 0 56 32 0 1 2\n",
        );
        write(root, "sys/block/zram1/mm_stat", "7 7 7 0 7 7 7 7 7\n");
        assert_eq!(pages_from_zram(root, 4096), Some(100));
        assert_eq!(read_compressed(root), Some((1000.0, Some(3.0))));
        write(root, "sys/block/zram0/mm_stat", "0 0 0 0 0 0 0 0 0\n");
        assert_eq!(read_compressed(root), Some((0.0, None)));
    }

    // Mistake caught: a file system counted once for each place it is mounted at (a sandbox mounts
    // the same one again), one of another kind counted with it, or a place with a space in its name
    // that is never found.
    #[test]
    fn each_file_system_in_memory_is_listed_once() {
        let text = "\
22 1 0:20 / /proc rw,nosuid shared:5 - proc proc rw
41 30 0:36 / /tmp rw,nosuid shared:19 - tmpfs tmpfs rw,size=8136468k
52 30 0:36 /inner /srv/copy rw - tmpfs tmpfs rw,size=8136468k
60 30 0:52 / /run/a\\040b rw shared:3 master:1 - tmpfs none rw
61 30 0:6 / /dev rw - devtmpfs dev rw
";
        assert_eq!(
            parse_tmpfs_mounts(text),
            [PathBuf::from("/tmp"), PathBuf::from("/run/a b")]
        );
    }

    // Mistake caught: kibibytes taken for bytes, or a line whose name only contains the word
    // (`ShmemHugePages`) read as the shared memory.
    #[test]
    fn the_shared_memory_is_the_shmem_line_in_bytes() {
        let text = "ShmemHugePages:     512 kB\nShmem:            2048 kB\n";
        assert_eq!(parse_shmem(text), Some(2_097_152.0));
        assert_eq!(parse_shmem("MemTotal: 1 kB\n"), None);
    }

    // Mistake caught: the free space of the file system, or its size, reported as what its files
    // take, and a folder that is not in memory counted as if it were.
    #[test]
    #[cfg(target_os = "linux")]
    #[cfg_attr(miri, ignore)]
    fn a_file_written_to_memory_raises_what_is_used_and_a_folder_on_a_disk_has_no_answer() {
        assert_eq!(used_bytes(Path::new("/proc")), None);
        let Some(before) = used_bytes(Path::new("/dev/shm")) else {
            return; // a machine or a container without it
        };
        let mut file = tempfile::NamedTempFile::new_in("/dev/shm").expect("a file in memory");
        std::io::Write::write_all(&mut file, &vec![1; 8 << 20]).expect("write 8 MiB");
        let after = used_bytes(Path::new("/dev/shm")).expect("it answered before");
        // Other programs use it too, so only most of the growth is certain.
        assert!(after >= before + (4 << 20), "{before} to {after}");
    }

    // Mistake caught: a count since boot reported as a rate by the first tick, pages reported as
    // bytes, or a machine without the files reported as one that never swaps.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_first_tick_measures_nothing_and_the_second_reports_bytes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        let mut paging = Paging::new(root.to_owned());
        let mut context = Context::default();
        let mut out = Vec::new();
        let status = paging.read(&mut context, &mut out);
        assert!(matches!(
            status.state,
            crate::types::SourceState::Unavailable { .. }
        ));
        write(root, "proc/vmstat", "pgmajfault 10\npswpin 0\n");
        paging.read(&mut context, &mut out);
        assert!(out.is_empty());
        write(root, "proc/vmstat", "pgmajfault 110\npswpin 100\n");
        std::thread::sleep(std::time::Duration::from_millis(20));
        paging.read(&mut context, &mut out);
        let value = |quantity: Quantity| {
            out.iter()
                .find(|reading| reading.quantity == quantity)
                .map(|reading| reading.value)
        };
        let faults = value(Quantity::HardFaults).expect("a rate");
        let bytes = value(Quantity::SwapIn).expect("a rate");
        assert!(faults > 0.0 && faults <= 100.0 / 0.02);
        assert_eq!((bytes / faults).round() as u64, page_size());
        assert_eq!(value(Quantity::SwapOut), None, "the kernel did not say");
    }
}
