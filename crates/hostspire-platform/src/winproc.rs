//! The process list of Windows, parsed from one system-wide answer that opens no process.
//!
//! `NtQuerySystemInformation` with `SystemProcessInformation` returns every process in one
//! buffer: an array of `SYSTEM_PROCESS_INFORMATION` entries, each followed by its threads. The
//! call is in `windows/processes`; everything here only reads bytes, with a bounds check on every
//! access, so tests run it on any system.
//!
//! What Microsoft documents (`NtQuerySystemInformation`, `winternl.h`): the entry layout up to
//! `PrivatePageCount`, including the image name, the process id, the parent id and the working
//! set; the array is walked with `NextEntryOffset`, which is 0 on the last entry. The creation,
//! user and kernel times, the hard faults and the I/O counters sit in fields the header names
//! `Reserved1` and `Reserved7`. They have kept their place since Windows NT 4 (the hard faults since
//! Windows 7) and Task Manager and every process viewer read them, but Microsoft calls the whole structure "subject to change", so
//! [`recognises_layout`] checks the list against the process that asks, and a system that fails
//! the check makes the source unavailable instead of producing wrong numbers. Only the 64-bit
//! layout is read.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use time::OffsetDateTime;

/// Size in bytes of `SYSTEM_PROCESS_INFORMATION` on 64-bit Windows, without its threads.
const HEADER: usize = 256;
/// More processes than any system runs; a longer list is damaged.
const MAX_PROCESSES: usize = 65_536;
/// An image name is a file name; longer ones are damaged. In bytes.
const MAX_NAME_BYTES: usize = 1024;

const NEXT_ENTRY: usize = 0;
const HARD_FAULTS: usize = 16;
const CREATE_TIME: usize = 32;
const USER_TIME: usize = 40;
const KERNEL_TIME: usize = 48;
const NAME_LENGTH: usize = 56;
const NAME_POINTER: usize = 64;
const PID: usize = 80;
const PARENT: usize = 88;
const PAGE_FAULTS: usize = 128;
const WORKING_SET: usize = 144;
const READ_BYTES: usize = 232;
const WRITE_BYTES: usize = 240;

/// 100-nanosecond intervals between 1601-01-01 and 1970-01-01.
const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;
/// The year 2000, as a file time: no process of a running Windows was created before it.
const YEAR_2000_AS_FILETIME: u64 = 125_911_584_000_000_000;
const TICKS_PER_SECOND: u64 = 10_000_000;

/// One process as the system lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawProcess {
    pub pid: u32,
    /// The process that created it; it may have ended since.
    pub parent: u32,
    /// File name of its image; empty for the idle process and when the name is unreadable.
    pub name: String,
    /// Creation time, as a file time (100 ns since 1601).
    pub created: u64,
    /// User plus kernel time, in 100 ns.
    pub cpu_time: u64,
    /// Working set in bytes.
    pub working_set: u64,
    /// Page faults that had to be read from a disk, since it started; the count starts over at
    /// 2^32. `None` when it is more than all its page faults, which says that one of the two is
    /// something else or has started over.
    pub hard_faults: Option<u32>,
    /// Bytes read from files, pipes and devices, in total since it started.
    pub read_bytes: u64,
    /// Bytes written to files, pipes and devices, in total since it started.
    pub write_bytes: u64,
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    Some(u16::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    Some(u32::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    Some(u64::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

/// Reads the answer of the call. `base` is the address the buffer had when the system wrote it:
/// the image names are pointers into the same buffer and are turned into offsets with it. The
/// buffer is untrusted: an entry that does not fit ends the list, a name that points elsewhere
/// is left empty.
pub(crate) fn parse_processes(bytes: &[u8], base: u64) -> Vec<RawProcess> {
    let mut processes = Vec::new();
    let mut offset = 0usize;
    while processes.len() < MAX_PROCESSES {
        let Some(entry) = bytes.get(offset..).filter(|rest| rest.len() >= HEADER) else {
            break;
        };
        if let Some(process) = parse_entry(entry, bytes, base) {
            processes.push(process);
        }
        let next = u32_at(entry, NEXT_ENTRY).unwrap_or(0) as usize;
        // The last entry says 0. Any other value must move forward past this entry's own
        // header and stay inside the buffer, so the walk always advances and always ends.
        if next < HEADER {
            break;
        }
        match offset.checked_add(next) {
            Some(following) if following < bytes.len() => offset = following,
            _ => break,
        }
    }
    processes
}

fn parse_entry(entry: &[u8], whole: &[u8], base: u64) -> Option<RawProcess> {
    let pid = u32::try_from(u64_at(entry, PID)?).ok()?;
    // A parent that does not fit a process id is not one; 0 means none.
    let parent = u32::try_from(u64_at(entry, PARENT)?).unwrap_or(0);
    let user = u64_at(entry, USER_TIME)?;
    let kernel = u64_at(entry, KERNEL_TIME)?;
    Some(RawProcess {
        pid,
        parent,
        name: read_name(entry, whole, base).unwrap_or_default(),
        created: u64_at(entry, CREATE_TIME)?,
        cpu_time: user.saturating_add(kernel),
        working_set: u64_at(entry, WORKING_SET)?,
        hard_faults: u32_at(entry, HARD_FAULTS)
            .filter(|hard| u32_at(entry, PAGE_FAULTS).is_some_and(|all| *hard <= all)),
        read_bytes: u64_at(entry, READ_BYTES)?,
        write_bytes: u64_at(entry, WRITE_BYTES)?,
    })
}

/// The `UNICODE_STRING` image name of an entry, when it points inside the buffer.
fn read_name(entry: &[u8], whole: &[u8], base: u64) -> Option<String> {
    let length = usize::from(u16_at(entry, NAME_LENGTH)?);
    if length == 0 || length > MAX_NAME_BYTES || !length.is_multiple_of(2) {
        return None;
    }
    let start = usize::try_from(u64_at(entry, NAME_POINTER)?.checked_sub(base)?).ok()?;
    let end = start.checked_add(length)?;
    let units: Vec<u16> = whole
        .get(start..end)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// A file time as a date, or `None` for the zero some system processes have.
pub(crate) fn file_time_to_date(file_time: u64) -> Option<OffsetDateTime> {
    let ticks = file_time.checked_sub(UNIX_EPOCH_AS_FILETIME)?;
    // 100 ns per tick; a tick count that large still fits in an `i128`.
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ticks) * 100).ok()
}

/// The present moment as a file time.
#[cfg(windows)]
pub(crate) fn now_as_file_time() -> u64 {
    let since_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    UNIX_EPOCH_AS_FILETIME
        .saturating_add(since_unix.as_secs().saturating_mul(TICKS_PER_SECOND))
        .saturating_add(u64::from(since_unix.subsec_nanos() / 100))
}

/// Whether the list has the layout this module reads, judged by the process that asks: it must
/// be listed under its own file name, created after the year 2000 and not in the future, and
/// have used some CPU. A layout that moved the fields would fail at least one of these.
pub(crate) fn recognises_layout(
    processes: &[RawProcess],
    own_pid: u32,
    own_name: &str,
    now: u64,
) -> bool {
    processes
        .iter()
        .find(|process| process.pid == own_pid)
        .is_some_and(|own| {
            own.name.eq_ignore_ascii_case(own_name)
                && own.created > YEAR_2000_AS_FILETIME
                && own.created <= now.saturating_add(60 * TICKS_PER_SECOND)
                && own.cpu_time > 0
                && own.working_set > 0
        })
}

/// Turns cumulative CPU time into the share of the whole machine used since the previous call.
#[derive(Debug, Default)]
pub(crate) struct CpuTracker {
    /// CPU time at the previous call, by process id and creation time, so a reused id starts
    /// again.
    previous: HashMap<(u32, u64), u64>,
}

impl CpuTracker {
    /// Percent of the whole machine per process id. A process without an earlier measurement,
    /// and every process on the first call, has none: nothing is invented.
    pub(crate) fn update(
        &mut self,
        processes: &[RawProcess],
        elapsed: Option<Duration>,
        cores: usize,
    ) -> HashMap<u32, f64> {
        // 100 ns of CPU time that the whole machine can use in the elapsed time.
        let capacity = elapsed
            .map(|elapsed| elapsed.as_secs_f64() * TICKS_PER_SECOND as f64 * cores.max(1) as f64)
            .filter(|capacity| *capacity > 0.0);
        let mut percents = HashMap::new();
        let mut next = HashMap::with_capacity(processes.len());
        for process in processes {
            let key = (process.pid, process.created);
            if let (Some(capacity), Some(before)) = (capacity, self.previous.get(&key))
                && process.cpu_time >= *before
            {
                let used = (process.cpu_time - *before) as f64;
                percents.insert(process.pid, (used / capacity * 100.0).clamp(0.0, 100.0));
            }
            next.insert(key, process.cpu_time);
        }
        self.previous = next;
        percents
    }
}

/// What a process did in one tick, each second.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct ProcessRates {
    pub hard_faults: Option<f64>,
    pub read: Option<f64>,
    pub written: Option<f64>,
}

/// Turns the totals that the system counts for each process into what happened since the previous
/// call.
#[derive(Debug, Default)]
pub(crate) struct RateTracker {
    /// The processes of the previous call, by process id and creation time.
    previous: HashMap<(u32, u64), RawProcess>,
}

impl RateTracker {
    /// The rates of each process by process id, and the hard faults of all of them together. A
    /// process that is new has no rates of its own, but what it did since it started is in the sum,
    /// because it was not there at the previous call. What a process that has ended did last is lost.
    pub(crate) fn update(
        &mut self,
        processes: &[RawProcess],
        elapsed: Option<Duration>,
    ) -> (HashMap<u32, ProcessRates>, Option<f64>) {
        let seconds = elapsed
            .map(|elapsed| elapsed.as_secs_f64())
            .filter(|seconds| *seconds > 0.0);
        let mut rates = HashMap::new();
        let mut faults: Option<u64> = None;
        for process in processes {
            let before = self.previous.get(&(process.pid, process.created));
            let since = match before {
                Some(before) => process
                    .hard_faults
                    .zip(before.hard_faults)
                    .map(|(now, then)| now.wrapping_sub(then)),
                None => process.hard_faults,
            };
            if let Some(since) = since {
                faults = Some(faults.unwrap_or(0).saturating_add(u64::from(since)));
            }
            if let (Some(seconds), Some(before)) = (seconds, before) {
                let moved =
                    |now: u64, then: u64| now.checked_sub(then).map(|bytes| bytes as f64 / seconds);
                rates.insert(
                    process.pid,
                    ProcessRates {
                        hard_faults: since.map(|count| f64::from(count) / seconds),
                        read: moved(process.read_bytes, before.read_bytes),
                        written: moved(process.write_bytes, before.write_bytes),
                    },
                );
            }
        }
        self.previous = processes
            .iter()
            .map(|process| ((process.pid, process.created), process.clone()))
            .collect();
        let faults = faults
            .zip(seconds)
            .map(|(count, seconds)| count as f64 / seconds);
        (rates, faults)
    }
}

/// The memory that the pages which Windows keeps compressed take: the working set of the process
/// that holds them, which older versions name without the space. `None` when compression is off.
pub(crate) fn compression_store(processes: &[RawProcess]) -> Option<u64> {
    processes
        .iter()
        .find(|process| {
            process.name.eq_ignore_ascii_case("Memory Compression")
                || process.name.eq_ignore_ascii_case("MemCompression")
        })
        .map(|process| process.working_set)
}

/// The process that an instance of a graphics counter names, as in `pid_1234_luid_0x00000000_...`.
fn pid_of(instance: &str) -> Option<u32> {
    let (pid, _) = instance.strip_prefix("pid_")?.split_once('_')?;
    pid.parse().ok()
}

/// The memory of the graphics cards that each process takes, from the instances of the counter
/// `GPU Process Memory(*)\Dedicated Usage`, one for each process and card.
pub(crate) fn gpu_memory_by_process(instances: &[(String, Option<f64>)]) -> HashMap<u32, u64> {
    let mut by_process: HashMap<u32, u64> = HashMap::new();
    for (name, value) in instances {
        let Some(bytes) = value.filter(|value| value.is_finite() && *value >= 0.0) else {
            continue;
        };
        if let Some(pid) = pid_of(name) {
            let slot = by_process.entry(pid).or_insert(0);
            *slot = slot.saturating_add(bytes as u64);
        }
    }
    by_process
}

/// GPU use per process from the instances of the counter `GPU Engine(*)\Utilization Percentage`.
///
/// An instance is named like `pid_1234_luid_0x00000000_0x0000AB12_phys_0_eng_3_engtype_3D`. The
/// use of a process on one kind of engine is the sum over its engines of that kind, and its use
/// is the busiest kind, which is how Task Manager shows it. Instances without a process id or
/// without a valid value are left out.
pub(crate) fn gpu_by_process(instances: &[(String, Option<f64>)]) -> HashMap<u32, f64> {
    let mut by_engine: HashMap<(u32, &str), f64> = HashMap::new();
    for (name, value) in instances {
        let Some(value) = value.filter(|value| value.is_finite() && *value >= 0.0) else {
            continue;
        };
        let Some(pid) = pid_of(name) else {
            continue;
        };
        let kind = name.split_once("_engtype_").map_or("", |(_, kind)| kind);
        *by_engine.entry((pid, kind)).or_insert(0.0) += value;
    }
    let mut by_process: HashMap<u32, f64> = HashMap::new();
    for ((pid, _), sum) in by_engine {
        let busiest = by_process.entry(pid).or_insert(0.0);
        *busiest = busiest.max(sum.min(100.0));
    }
    by_process
}

/// How many times the image path of a process is asked for before the refusal is believed.
///
/// A process that has just started can refuse because the system has not finished setting it up,
/// so one refusal says little. A few more tries on the next ticks find the path of those, and the
/// cap keeps a process that really refuses (one of another user, one that is protected) from
/// being opened on every tick for as long as it runs: a program that guards itself can take
/// repeated opens for an attack.
const PATH_ATTEMPTS: u8 = 3;

#[derive(Default)]
struct PathEntry {
    path: Option<PathBuf>,
    attempts: u8,
}

/// The image path of each process, by process id and creation time.
#[derive(Default)]
pub(crate) struct PathCache {
    entries: HashMap<(u32, u64), PathEntry>,
}

impl PathCache {
    /// Forgets the processes that ended, and asks `lookup` (with the process id) for the path of
    /// those that have none and have been asked for fewer than [`PATH_ATTEMPTS`] times.
    pub(crate) fn refresh(
        &mut self,
        processes: &[(u32, u64)],
        mut lookup: impl FnMut(u32) -> Option<PathBuf>,
    ) {
        let live: HashSet<(u32, u64)> = processes.iter().copied().collect();
        self.entries.retain(|key, _| live.contains(key));
        for &(pid, created) in processes {
            let entry = self.entries.entry((pid, created)).or_default();
            if entry.path.is_none() && entry.attempts < PATH_ATTEMPTS {
                entry.attempts += 1;
                entry.path = lookup(pid);
            }
        }
    }

    /// The path found for the process, when there is one.
    pub(crate) fn get(&self, key: (u32, u64)) -> Option<PathBuf> {
        self.entries.get(&key)?.path.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const BASE: u64 = 0x0000_7000_1000_0000;

    /// The header of an entry whose extent is the header plus `extra` bytes.
    fn entry(process: &RawProcess, name_at: u64, extra: usize) -> Vec<u8> {
        let mut head = vec![0u8; HEADER];
        let next = (HEADER + extra) as u32;
        head[NEXT_ENTRY..NEXT_ENTRY + 4].copy_from_slice(&next.to_le_bytes());
        head[CREATE_TIME..CREATE_TIME + 8].copy_from_slice(&process.created.to_le_bytes());
        head[USER_TIME..USER_TIME + 8].copy_from_slice(&process.cpu_time.to_le_bytes());
        let length = (process.name.encode_utf16().count() * 2) as u16;
        head[NAME_LENGTH..NAME_LENGTH + 2].copy_from_slice(&length.to_le_bytes());
        head[NAME_POINTER..NAME_POINTER + 8].copy_from_slice(&name_at.to_le_bytes());
        head[PID..PID + 8].copy_from_slice(&u64::from(process.pid).to_le_bytes());
        head[PARENT..PARENT + 8].copy_from_slice(&u64::from(process.parent).to_le_bytes());
        head[WORKING_SET..WORKING_SET + 8].copy_from_slice(&process.working_set.to_le_bytes());
        let faults = process.hard_faults.unwrap_or(0);
        head[HARD_FAULTS..HARD_FAULTS + 4].copy_from_slice(&faults.to_le_bytes());
        head[PAGE_FAULTS..PAGE_FAULTS + 4].copy_from_slice(&(faults + 1).to_le_bytes());
        head[READ_BYTES..READ_BYTES + 8].copy_from_slice(&process.read_bytes.to_le_bytes());
        head[WRITE_BYTES..WRITE_BYTES + 8].copy_from_slice(&process.write_bytes.to_le_bytes());
        head
    }

    /// A buffer as the system lays it out: for each process its header, some thread bytes and
    /// then its name, with the name pointer holding the address the buffer would have at `BASE`.
    fn buffer(processes: &[RawProcess]) -> Vec<u8> {
        let mut bytes: Vec<u8> = Vec::new();
        for (index, process) in processes.iter().enumerate() {
            let name: Vec<u8> = process
                .name
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();
            let threads = 3 * 80;
            let start = bytes.len();
            // The name follows the threads, inside the entry's own extent.
            let name_at = BASE + (start + HEADER + threads) as u64;
            let mut head = entry(process, name_at, threads + name.len() + 8);
            if index + 1 == processes.len() {
                head[NEXT_ENTRY..NEXT_ENTRY + 4].copy_from_slice(&0u32.to_le_bytes());
            }
            bytes.extend(head);
            bytes.extend(vec![0u8; threads]);
            bytes.extend(&name);
            bytes.extend([0u8; 8]);
        }
        bytes
    }

    fn process(pid: u32, name: &str) -> RawProcess {
        RawProcess {
            pid,
            parent: 4,
            name: name.to_owned(),
            created: YEAR_2000_AS_FILETIME + 1_000 * TICKS_PER_SECOND,
            cpu_time: 5 * TICKS_PER_SECOND,
            working_set: 64 * 1024 * 1024,
            hard_faults: Some(pid),
            read_bytes: 1000,
            write_bytes: 2000,
        }
    }

    // Mistake caught: a field read at the wrong offset, a name that loses its characters, or the
    // walk skipping or repeating an entry that has threads after it.
    #[test]
    fn every_listed_process_is_read_with_its_own_fields() {
        let listed = [
            process(10, "chrome.exe"),
            process(20, "Spiel.exe"),
            process(30, "a.exe"),
        ];
        let read = parse_processes(&buffer(&listed), BASE);
        let expected: Vec<RawProcess> = listed.to_vec();
        assert_eq!(read, expected);
    }

    // Mistake caught: a damaged answer panics the sampler, loops forever, or invents a name from
    // memory outside the buffer.
    #[test]
    fn a_damaged_list_ends_early_and_a_stray_name_is_left_empty() {
        let bytes = buffer(&[process(10, "a.exe"), process(20, "b.exe")]);
        // Cut anywhere: whatever is read is a prefix of the truth.
        for end in 0..bytes.len() {
            let read = parse_processes(&bytes[..end], BASE);
            assert!(read.len() <= 2);
            for item in &read {
                assert!(item.pid == 10 || item.pid == 20);
            }
        }
        // A next-entry offset that does not move forward, or leaves the buffer, ends the walk.
        let mut backwards = bytes.clone();
        backwards[NEXT_ENTRY..NEXT_ENTRY + 4].copy_from_slice(&8u32.to_le_bytes());
        assert_eq!(parse_processes(&backwards, BASE).len(), 1);
        let mut beyond = bytes.clone();
        beyond[NEXT_ENTRY..NEXT_ENTRY + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse_processes(&beyond, BASE).len(), 1);
        // A name pointer outside the buffer, or one that runs past its end, gives no name.
        for pointer in [BASE - 8, BASE + bytes.len() as u64 - 2, u64::MAX] {
            let mut stray = bytes.clone();
            stray[NAME_POINTER..NAME_POINTER + 8].copy_from_slice(&pointer.to_le_bytes());
            let read = parse_processes(&stray, BASE);
            assert_eq!(read[0].name, "");
            assert_eq!(read[0].pid, 10);
        }
    }

    proptest! {
        #[test]
        #[cfg_attr(miri, ignore)]
        fn no_bytes_make_the_parser_panic_or_run_long(
            bytes in proptest::collection::vec(any::<u8>(), 0..2048),
            base in any::<u64>(),
        ) {
            prop_assert!(parse_processes(&bytes, base).len() <= bytes.len() / HEADER + 1);
        }
    }

    // Mistake caught: the layout check accepts a list whose fields moved, so that wrong times or
    // sizes are reported as readings.
    #[test]
    fn the_layout_is_recognised_only_when_the_asking_process_looks_right() {
        let now = YEAR_2000_AS_FILETIME + 2_000 * TICKS_PER_SECOND;
        let own = process(77, "Hostspire.exe");
        let list = |own: RawProcess| vec![process(4, "System"), own];
        assert!(recognises_layout(
            &list(own.clone()),
            77,
            "hostspire.exe",
            now
        ));
        assert!(!recognises_layout(
            &list(own.clone()),
            78,
            "hostspire.exe",
            now
        ));
        assert!(!recognises_layout(&list(own.clone()), 77, "other.exe", now));
        for broken in [
            RawProcess {
                created: 0,
                ..own.clone()
            },
            RawProcess {
                created: now + 3600 * TICKS_PER_SECOND,
                ..own.clone()
            },
            RawProcess {
                cpu_time: 0,
                ..own.clone()
            },
            RawProcess {
                working_set: 0,
                ..own.clone()
            },
        ] {
            assert!(!recognises_layout(&list(broken), 77, "hostspire.exe", now));
        }
    }

    // Mistake caught: the faults of a game that has just started missing from those of the machine,
    // although it is what makes the disk busy, all that a process did since it started given as its
    // own rate, or a count that started over read as billions.
    #[test]
    fn rates_need_two_readings_and_the_machine_counts_the_new_processes_too() {
        let with = |pid: u32, faults: u32, read: u64| RawProcess {
            hard_faults: Some(faults),
            read_bytes: read,
            ..process(pid, "a.exe")
        };
        let mut tracker = RateTracker::default();
        let two = Some(Duration::from_secs(2));
        assert_eq!(
            tracker.update(&[with(10, u32::MAX, 100)], None),
            (HashMap::new(), None)
        );
        let (rates, all) = tracker.update(&[with(10, 9, 700), with(20, 30, 50)], two);
        assert_eq!(rates[&10].hard_faults, Some(5.0));
        assert_eq!(rates[&10].read, Some(300.0));
        assert_eq!(rates.get(&20), None);
        assert_eq!(all, Some(20.0));
    }

    // Mistake caught: a machine that compresses no memory recorded with a zero, or one of an older
    // version of Windows, which gives the process another name, with nothing.
    #[test]
    fn compressed_memory_is_what_its_process_holds_and_absent_without_one() {
        let mut list = vec![process(4, "System")];
        assert_eq!(compression_store(&list), None);
        list.push(process(50, "MemCompression"));
        assert_eq!(compression_store(&list), Some(64 * 1024 * 1024));
        list[1].name = "Memory Compression".to_owned();
        assert_eq!(compression_store(&list), Some(64 * 1024 * 1024));
    }

    // Mistake caught: the memory that a program takes on two cards counted once, or an instance
    // without a valid value read as zero.
    #[test]
    fn video_memory_is_added_over_the_cards_of_a_process() {
        let instance = |name: &str, value| (name.to_owned(), value);
        let memory = gpu_memory_by_process(&[
            instance("pid_7_luid_0x0_0xA_phys_0", Some(100.0)),
            instance("pid_7_luid_0x0_0xB_phys_0", Some(20.0)),
            instance("pid_8_luid_0x0_0xA_phys_0", None),
            instance("_Total", Some(999.0)),
        ]);
        assert_eq!(memory, HashMap::from([(7, 120)]));
    }

    // Mistake caught: CPU shares computed from totals instead of changes, a reused process id
    // inheriting the old process's time, or a reading invented on the first call.
    #[test]
    fn cpu_share_is_the_change_of_cpu_time_over_what_the_machine_could_give() {
        let mut tracker = CpuTracker::default();
        let busy = |cpu_seconds: u64| RawProcess {
            cpu_time: cpu_seconds * TICKS_PER_SECOND,
            ..process(10, "a.exe")
        };
        let second = Some(Duration::from_secs(1));
        assert!(tracker.update(&[busy(100)], second, 4).is_empty());
        // Two cores' worth of one second out of 4 cores: 50 percent of the machine.
        let shares = tracker.update(&[busy(102)], second, 4);
        assert!((shares[&10] - 50.0).abs() < 1e-9);
        // The same id with another creation time is another process, with no history.
        let reused = RawProcess {
            created: busy(0).created + 1,
            ..busy(500)
        };
        assert!(tracker.update(&[reused], second, 4).is_empty());
        // Time going backwards and a missing interval give no reading.
        assert!(tracker.update(&[busy(10)], second, 4).is_empty());
        assert!(tracker.update(&[busy(1)], second, 4).is_empty());
        assert!(tracker.update(&[busy(2)], None, 4).is_empty());
    }

    // Mistake caught: GPU use summed over unlike engines past 100 percent, taken from the wrong
    // process, or read from an instance that has no process.
    #[test]
    fn gpu_use_is_the_busiest_engine_kind_of_each_process() {
        let named = |name: &str, value: f64| (name.to_owned(), Some(value));
        let instances = [
            named("pid_10_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 30.0),
            named("pid_10_luid_0x0_0x1_phys_0_eng_1_engtype_3D", 25.0),
            named("pid_10_luid_0x0_0x1_phys_0_eng_2_engtype_Copy", 40.0),
            named(
                "pid_20_luid_0x0_0x1_phys_0_eng_0_engtype_VideoDecode",
                150.0,
            ),
            named("pid_x_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 5.0),
            named("_Total", 99.0),
            (
                "pid_30_luid_0x0_0x1_phys_0_eng_0_engtype_3D".to_owned(),
                None,
            ),
        ];
        let usage = gpu_by_process(&instances);
        assert!((usage[&10] - 55.0).abs() < 1e-9);
        assert!((usage[&20] - 100.0).abs() < 1e-9);
        assert_eq!(usage.len(), 2);
    }

    #[test]
    fn file_times_become_dates_and_the_epoch_is_not_a_date() {
        let date = file_time_to_date(UNIX_EPOCH_AS_FILETIME + 86_400 * TICKS_PER_SECOND);
        assert_eq!(date.map(OffsetDateTime::unix_timestamp), Some(86_400));
        assert_eq!(file_time_to_date(0), None);
    }

    // Mistake caught: a process that refused once, only because it had just started, left
    // without a path for as long as it runs (so it is never told apart from the programs the
    // person runs); or the opposite, a process that really refuses opened on every tick.
    #[test]
    fn a_refused_path_is_asked_for_again_a_few_times_and_then_believed() {
        let mut cache = PathCache::default();
        let process = [(7_u32, 100_u64)];
        let mut asked = 0;
        // Refuses twice, then answers.
        for _ in 0..3 {
            cache.refresh(&process, |_| {
                asked += 1;
                (asked == 3).then(|| PathBuf::from("a/program"))
            });
        }
        assert_eq!(cache.get((7, 100)), Some(PathBuf::from("a/program")));
        cache.refresh(&process, |_| {
            panic!("a path that is known is not asked for")
        });

        // Refuses for ever: asked three times and no more.
        let mut refused = PathCache::default();
        let mut asked = 0;
        for _ in 0..10 {
            refused.refresh(&process, |_| {
                asked += 1;
                None
            });
        }
        assert_eq!(asked, 3);
        assert_eq!(refused.get((7, 100)), None);

        // A process that ended is forgotten, and the same id with another start is another one.
        refused.refresh(&[(7, 200)], |_| None);
        assert_eq!(refused.get((7, 100)), None);
    }
}
