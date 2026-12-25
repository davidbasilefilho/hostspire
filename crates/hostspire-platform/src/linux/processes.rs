//! What Linux says about each process beyond the list itself: how much of it is in the swap, how
//! often it waited for memory, how much it reads from and writes to the disks, and what it uses of
//! the graphics cards.
//!
//! All of it comes from `/proc`, which the kernel fills in without stopping or changing the process.
//! The graphics driver describes each open device in `/proc/<pid>/fdinfo`, which the kernel gives
//! only for the processes of the same person.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use time::OffsetDateTime;

use crate::types::{Observation, ProcessInfo, Quantity, SourceStatus};

/// How often what changes slowly, or costs more to read, is read: the swap of each process and
/// which of its open files are graphics devices. In between, only the devices found are read.
const SLOW: Duration = Duration::from_secs(10);

/// The process that the kernel starts its own threads from. They have no memory of their own.
const KERNEL_THREADS: u32 = 2;

/// A process, told from the next one with the same id by when it started.
type Key = (u32, Option<OffsetDateTime>);

fn key_of(process: &ProcessInfo) -> Key {
    (process.pid, process.started_at)
}

fn is_kernel_thread(process: &ProcessInfo) -> bool {
    process.pid == KERNEL_THREADS || process.parent == Some(KERNEL_THREADS)
}

/// The major faults of a process since it started, from its `stat`. The name in it can hold spaces
/// and brackets, so the fields are counted from the last bracket.
pub(crate) fn parse_major_faults(stat: &str) -> Option<u64> {
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(9)?.parse().ok()
}

/// The bytes of a process that are in the swap, from its `status`.
pub(crate) fn parse_swap(status: &str) -> Option<u64> {
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("VmSwap:"))?;
    parse_size(line)
}

/// What a process has read and written since it started, from its `io`: with the disks, and with
/// everything it reads and writes, which the kernel calls characters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Traffic {
    disk_read: Option<u64>,
    disk_written: Option<u64>,
    read: Option<u64>,
    written: Option<u64>,
}

pub(crate) fn parse_io(text: &str) -> Traffic {
    let mut traffic = Traffic::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let slot = match key {
            "read_bytes" => &mut traffic.disk_read,
            "write_bytes" => &mut traffic.disk_written,
            "rchar" => &mut traffic.read,
            "wchar" => &mut traffic.written,
            _ => continue,
        };
        *slot = value.trim().parse().ok();
    }
    traffic
}

/// A size as the kernel writes it: `200572 KiB`, `8 MiB`, `12 kB` or, without a unit, bytes.
fn parse_size(text: &str) -> Option<u64> {
    let mut words = text.split_whitespace();
    let number: u64 = words.next()?.parse().ok()?;
    let unit = match words.next() {
        None => 1,
        Some("KiB" | "kB") => 1 << 10,
        Some("MiB") => 1 << 20,
        Some("GiB") => 1 << 30,
        Some(_) => return None,
    };
    number.checked_mul(unit)
}

/// One engine of a graphics card, as one client has used it since it opened the card.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct EngineUse {
    /// Nanoseconds, or cycles of the engine when `total` is there.
    busy: u64,
    /// The cycles that passed on the engine, from the drivers that count in cycles.
    total: Option<u64>,
    /// How many engines of this kind the card has, which share the count.
    capacity: u64,
}

/// What tells a client of a graphics driver from the others: the card and the number it was given.
/// A file that is open in several processes, because it was inherited, is one client.
type ClientId = (String, u64);

/// What the driver says about one client, from `/proc/<pid>/fdinfo/<file>`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GpuClient {
    id: ClientId,
    engines: BTreeMap<String, EngineUse>,
    /// The memory of the card that it takes now. Absent when the card has none of its own.
    video_memory: Option<u64>,
    /// The memory it wanted on the card and that was moved to the system memory for lack of room.
    evicted: Option<u64>,
}

/// Reads the text of a graphics device in `fdinfo`; `None` when it is of another kind of file. The
/// format is `docs.kernel.org/gpu/drm-usage-stats.html`.
pub(crate) fn parse_gpu_client(text: &str) -> Option<GpuClient> {
    let mut client = GpuClient::default();
    let mut id = None;
    let mut older = None;
    let mut capacities = Vec::new();
    let add = |slot: &mut Option<u64>, bytes: Option<u64>| {
        if let Some(bytes) = bytes {
            *slot = Some(slot.unwrap_or(0).saturating_add(bytes));
        }
    };
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let number = || value.split_whitespace().next()?.parse::<u64>().ok();
        if key == "drm-pdev" {
            client.id.0 = value.to_owned();
        } else if key == "drm-client-id" {
            id = number();
        } else if key == "amd-evicted-vram" {
            client.evicted = parse_size(value);
        } else if let Some(engine) = key.strip_prefix("drm-engine-capacity-") {
            capacities.extend(number().map(|count| (engine.to_owned(), count)));
        } else if let Some(engine) = key
            .strip_prefix("drm-engine-")
            .or_else(|| key.strip_prefix("drm-cycles-"))
        {
            if let Some(busy) = number() {
                client.engines.entry(engine.to_owned()).or_default().busy = busy;
            }
        } else if let Some(engine) = key.strip_prefix("drm-total-cycles-") {
            client.engines.entry(engine.to_owned()).or_default().total = number();
        } else if let Some(region) = key.strip_prefix("drm-resident-") {
            if is_video_memory(region) {
                add(&mut client.video_memory, parse_size(value));
            }
        } else if let Some(region) = key.strip_prefix("drm-memory-")
            && is_video_memory(region)
        {
            // The name of the same figure in older kernels, which newer ones keep beside it.
            add(&mut older, parse_size(value));
        }
    }
    for (engine, capacity) in capacities {
        client.engines.entry(engine).or_default().capacity = capacity;
    }
    client.id.1 = id?;
    client.video_memory = client.video_memory.or(older);
    Some(client)
}

/// Whether a region is the card's own memory: `vram` on AMD and `vram0` or `local0` on Intel.
fn is_video_memory(region: &str) -> bool {
    region.starts_with("vram") || region.starts_with("local")
}

/// The type of an engine under the name that Windows gives it, so that it means the same on both.
/// Decoding and encoding are one type, because the newer cards do both on one queue, which the
/// drivers call by the name of either.
pub(crate) fn engine_type(name: &str) -> &'static str {
    let kind = name.split(['_', '-']).next().unwrap_or(name);
    match kind.trim_end_matches(|c: char| c.is_ascii_digit()) {
        "gfx" | "render" | "rcs" => "3D",
        "compute" | "ccs" => "Compute",
        "dma" | "copy" | "bcs" => "Copy",
        "dec" | "enc" | "video" | "vcs" | "vecs" | "uvd" | "vce" | "vcn" | "vpe" | "jpeg" => {
            "Video"
        }
        _ => "Other",
    }
}

/// How much of each engine `now` used since `before`, in percent, over `elapsed`.
pub(crate) fn engine_shares(
    before: &GpuClient,
    now: &GpuClient,
    elapsed: Duration,
) -> Vec<(String, f64)> {
    now.engines
        .iter()
        .filter_map(|(name, engine)| {
            // A driver lists an engine from its first use, so one that was not there was at zero.
            let earlier = before.engines.get(name).copied().unwrap_or_default();
            let busy = engine.busy.checked_sub(earlier.busy)? as f64;
            let whole = match engine.total {
                Some(total) => total.checked_sub(earlier.total?)? as f64,
                None => elapsed.as_nanos() as f64,
            } * engine.capacity.max(1) as f64;
            (whole > 0.0).then(|| (name.clone(), (busy / whole * 100.0).clamp(0.0, 100.0)))
        })
        .collect()
}

/// Where a client was found, to read it again without looking through every file.
struct Opened {
    owner: Key,
    file: String,
    client: GpuClient,
}

/// What the graphics cards did for the processes since the last reading.
#[derive(Debug, Default, PartialEq)]
struct GpuUse {
    /// The busiest engine of each process, in percent. A process whose clients are all new has none.
    by_process: HashMap<u32, f64>,
    memory: HashMap<u32, u64>,
    /// The busiest engine of each type, in percent.
    by_engine: BTreeMap<&'static str, f64>,
    evicted: Option<u64>,
}

/// Follows the clients of the graphics drivers.
#[derive(Default)]
struct GpuClients {
    opened: HashMap<ClientId, Opened>,
    last_read: Option<Instant>,
    last_scan: Option<Instant>,
}

impl GpuClients {
    fn read(&mut self, root: &Path, processes: &[ProcessInfo], now: Instant) -> GpuUse {
        let due = self
            .last_scan
            .is_none_or(|last| now.duration_since(last) >= SLOW);
        let current = if due {
            self.last_scan = Some(now);
            scan(root, processes)
        } else {
            self.reread(root, processes)
        };
        let elapsed = self.last_read.map(|last| now.duration_since(last));
        self.last_read = Some(now);
        let gpu = compare(&self.opened, &current, elapsed);
        self.opened = current;
        gpu
    }

    /// The clients of the last reading that are still there, as they are now.
    fn reread(&self, root: &Path, processes: &[ProcessInfo]) -> HashMap<ClientId, Opened> {
        let alive: BTreeSet<Key> = processes.iter().map(key_of).collect();
        self.opened
            .iter()
            .filter(|(_, opened)| alive.contains(&opened.owner))
            .filter_map(|(id, opened)| {
                let path = root
                    .join("proc")
                    .join(opened.owner.0.to_string())
                    .join("fdinfo")
                    .join(&opened.file);
                // Another file can have the number now.
                let client = parse_gpu_client(&fs::read_to_string(path).ok()?)?;
                (client.id == *id).then(|| {
                    let opened = Opened {
                        owner: opened.owner,
                        file: opened.file.clone(),
                        client,
                    };
                    (id.clone(), opened)
                })
            })
            .collect()
    }
}

/// Every client of a graphics driver, each with the oldest process that has it open. A child
/// inherits the open files of its parent and uses none of them, so counting a client for each
/// process that has it would count the parent again under the name of every child.
fn scan(root: &Path, processes: &[ProcessInfo]) -> HashMap<ClientId, Opened> {
    let mut found = HashMap::new();
    let mut oldest: Vec<&ProcessInfo> = processes
        .iter()
        .filter(|process| !is_kernel_thread(process))
        .collect();
    oldest.sort_by_key(|process| (process.started_at, process.pid));
    for process in oldest {
        let folder = root.join("proc").join(process.pid.to_string());
        let Ok(files) = fs::read_dir(folder.join("fd")) else {
            continue;
        };
        for file in files.flatten() {
            // Only the kind of file matters, and no other name is kept.
            if !fs::read_link(file.path()).is_ok_and(|target| target.starts_with("/dev/dri")) {
                continue;
            }
            let name = file.file_name().to_string_lossy().into_owned();
            let client = fs::read_to_string(folder.join("fdinfo").join(&name))
                .ok()
                .and_then(|text| parse_gpu_client(&text));
            if let Some(client) = client {
                found.entry(client.id.clone()).or_insert(Opened {
                    owner: key_of(process),
                    file: name,
                    client,
                });
            }
        }
    }
    found
}

/// What the clients of `now` did since `before`.
fn compare(
    before: &HashMap<ClientId, Opened>,
    now: &HashMap<ClientId, Opened>,
    elapsed: Option<Duration>,
) -> GpuUse {
    let mut gpu = GpuUse::default();
    let mut by_card: BTreeMap<(&str, String), f64> = BTreeMap::new();
    let mut by_process: BTreeMap<(u32, &str, String), f64> = BTreeMap::new();
    for (id, opened) in now {
        let pid = opened.owner.0;
        if let Some(bytes) = opened.client.video_memory {
            let slot = gpu.memory.entry(pid).or_insert(0);
            *slot = slot.saturating_add(bytes);
        }
        if let Some(bytes) = opened.client.evicted {
            gpu.evicted = Some(gpu.evicted.unwrap_or(0).saturating_add(bytes));
        }
        let (Some(earlier), Some(elapsed)) = (before.get(id), elapsed) else {
            continue;
        };
        gpu.by_process.entry(pid).or_insert(0.0);
        for (engine, percent) in engine_shares(&earlier.client, &opened.client, elapsed) {
            *by_card
                .entry((id.0.as_str(), engine.clone()))
                .or_insert(0.0) += percent;
            *by_process
                .entry((pid, id.0.as_str(), engine))
                .or_insert(0.0) += percent;
        }
    }
    for ((_, engine), percent) in by_card {
        let slot = gpu.by_engine.entry(engine_type(&engine)).or_insert(0.0);
        *slot = slot.max(percent.min(100.0));
    }
    for ((pid, _, _), percent) in by_process {
        let slot = gpu.by_process.entry(pid).or_insert(0.0);
        *slot = slot.max(percent.min(100.0));
    }
    gpu
}

/// What was counted for a process the last time.
#[derive(Debug, Clone, Copy, Default)]
struct Counts {
    faults: Option<u64>,
    traffic: Traffic,
    swap: Option<u64>,
}

/// Fills in the details of the processes, tick after tick.
pub(crate) struct Details {
    root: PathBuf,
    gpu: GpuClients,
    /// The types of engine seen so far, so that one that nobody uses any more is at zero.
    engines: BTreeSet<&'static str>,
    counts: HashMap<Key, Counts>,
    last_read: Option<Instant>,
    last_swap: Option<Instant>,
}

const GPU_ENGINES: &str = "linux.gpu-engines";
const PROCESS_GPU: &str = "processes.gpu";

impl Details {
    pub(crate) fn new(root: PathBuf) -> Details {
        Details {
            root,
            gpu: GpuClients::default(),
            engines: BTreeSet::new(),
            counts: HashMap::new(),
            last_read: None,
            last_swap: None,
        }
    }

    /// Reads the details of `processes` into them, and what the graphics cards did for all of them
    /// together into `out`.
    pub(crate) fn read(
        &mut self,
        processes: &mut [ProcessInfo],
        now: Instant,
        out: &mut Vec<Observation>,
    ) -> [SourceStatus; 2] {
        self.read_counts(processes, now);
        let gpu = self.gpu.read(&self.root, processes, now);
        for process in processes.iter_mut() {
            process.gpu_percent = gpu.by_process.get(&process.pid).copied();
            process.details.gpu_memory_bytes = gpu.memory.get(&process.pid).copied();
        }
        if self.gpu.opened.is_empty() {
            let reason = "no graphics driver tells what the programs of this person use: the driver of NVIDIA does not, and no program uses another card";
            return [
                SourceStatus::unavailable(PROCESS_GPU, &[], reason),
                SourceStatus::unavailable(GPU_ENGINES, &[Quantity::GpuEngineUtil], reason),
            ];
        }
        let mut provides = vec![Quantity::GpuEngineUtil];
        if !gpu.by_process.is_empty() {
            self.engines.extend(gpu.by_engine.keys());
            out.extend(self.engines.iter().filter_map(|engine| {
                Observation::new(
                    Quantity::GpuEngineUtil,
                    Some((*engine).to_owned()),
                    gpu.by_engine.get(engine).copied().unwrap_or(0.0),
                )
            }));
        }
        if let Some(evicted) = gpu.evicted {
            provides.push(Quantity::GpuMemEvicted);
            out.extend(Observation::new(
                Quantity::GpuMemEvicted,
                None,
                evicted as f64,
            ));
        }
        [
            SourceStatus::working(PROCESS_GPU, &[]),
            SourceStatus::working(GPU_ENGINES, &provides),
        ]
    }

    fn read_counts(&mut self, processes: &mut [ProcessInfo], now: Instant) {
        let seconds = self
            .last_read
            .map(|last| now.duration_since(last).as_secs_f64())
            .filter(|seconds| *seconds > 0.0);
        self.last_read = Some(now);
        let swap_due = self
            .last_swap
            .is_none_or(|last| now.duration_since(last) >= SLOW);
        if swap_due {
            self.last_swap = Some(now);
        }
        let mut next = HashMap::with_capacity(processes.len());
        for process in processes.iter_mut().filter(|one| !is_kernel_thread(one)) {
            let key = key_of(process);
            let before = self.counts.get(&key).copied();
            let folder = self.root.join("proc").join(process.pid.to_string());
            let read = |file: &str| fs::read_to_string(folder.join(file)).ok();
            let swap = match before {
                Some(before) if !swap_due => before.swap,
                _ => read("status").and_then(|text| parse_swap(&text)),
            };
            let counts = Counts {
                faults: read("stat").and_then(|text| parse_major_faults(&text)),
                traffic: read("io").map(|text| parse_io(&text)).unwrap_or_default(),
                swap,
            };
            let before = before.unwrap_or_default();
            let rate = |before: Option<u64>, now: Option<u64>| {
                Some(now?.checked_sub(before?)? as f64 / seconds?)
            };
            process.details.swap_bytes = swap;
            process.details.major_faults = rate(before.faults, counts.faults);
            let (then, now) = (before.traffic, counts.traffic);
            process.details.disk_read = rate(then.disk_read, now.disk_read);
            process.details.disk_write = rate(then.disk_written, now.disk_written);
            process.details.io_read = rate(then.read, now.read);
            process.details.io_write = rate(then.written, now.written);
            next.insert(key, counts);
        }
        self.counts = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ProcessDetails;

    const AMD: &str = "pos:\t0\nflags:\t02100002\ndrm-driver:\tamdgpu\ndrm-client-id:\t18\ndrm-pdev:\t0000:0a:00.0\ndrm-total-vram:\t300 KiB\ndrm-resident-vram:\t200 KiB\ndrm-resident-gtt:\t50 KiB\ndrm-memory-vram:\t200 KiB\ndrm-memory-gtt: \t50 KiB\namd-evicted-vram:\t2 MiB\ndrm-engine-gfx:\t1000000000 ns\ndrm-engine-enc:\t5 ns\n";

    // Mistake caught: the counts of a program whose name holds a bracket or a space read from the
    // wrong field, which gives a number that looks right.
    #[test]
    fn the_faults_are_found_behind_any_name() {
        let stat = "42 (a) b (c) S 1 42 42 0 -1 4194304 111 222 333 444 5 6 7 8";
        assert_eq!(parse_major_faults(stat), Some(333));
        assert_eq!(
            parse_swap("VmRSS:\t9 kB\nVmSwap:\t  12 kB\n"),
            Some(12 * 1024)
        );
        assert_eq!(
            parse_swap("Name:\tkworker\n"),
            None,
            "a kernel thread has no swap, which is not a zero"
        );
    }

    // Mistake caught: video memory counted twice, because newer kernels give it under two names,
    // system memory added to it, or a size in MiB read as KiB.
    #[test]
    fn a_client_is_read_once_whichever_names_the_kernel_uses() {
        let client = parse_gpu_client(AMD).expect("a client");
        assert_eq!(client.id, ("0000:0a:00.0".to_owned(), 18));
        assert_eq!(client.video_memory, Some(200 * 1024));
        assert_eq!(client.evicted, Some(2 << 20));
        assert_eq!(client.engines["gfx"].busy, 1_000_000_000);
        let old = "drm-client-id: 3\ndrm-memory-vram: 7 KiB\n";
        let client = parse_gpu_client(old).expect("a client");
        assert_eq!(client.video_memory, Some(7 * 1024));
        assert_eq!(parse_gpu_client("pos:\t0\nflags:\t02\n"), None);
    }

    // Mistake caught: a card with two engines of a kind at 200%, or the cycles of a driver that
    // counts them taken for nanoseconds.
    #[test]
    fn the_share_of_an_engine_follows_what_the_driver_counts() {
        let second = Duration::from_secs(1);
        let time = |busy: u64| {
            parse_gpu_client(&format!(
                "drm-client-id: 1\ndrm-engine-video: {busy} ns\ndrm-engine-capacity-video: 2\n"
            ))
            .expect("a client")
        };
        assert_eq!(
            engine_shares(&time(0), &time(1_000_000_000), second),
            [("video".to_owned(), 50.0)]
        );
        let cycles = |busy: u64, total: u64| {
            parse_gpu_client(&format!(
                "drm-client-id: 1\ndrm-cycles-rcs: {busy}\ndrm-total-cycles-rcs: {total}\n"
            ))
            .expect("a client")
        };
        assert_eq!(
            engine_shares(&cycles(10, 1000), &cycles(260, 2000), second),
            [("rcs".to_owned(), 25.0)]
        );
        assert!(
            engine_shares(&time(9), &time(3), second).is_empty(),
            "a count that went back says nothing"
        );
    }

    fn process(pid: u32, started: i64) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent: None,
            name: "program".to_owned(),
            exe: None,
            cwd: None,
            started_at: OffsetDateTime::from_unix_timestamp(started).ok(),
            cpu_percent: None,
            memory_bytes: 1,
            gpu_percent: None,
            details: ProcessDetails::default(),
        }
    }

    #[cfg(unix)]
    fn open_card(root: &Path, pid: u32, file: u32, text: &str) {
        let folder = root.join("proc").join(pid.to_string());
        fs::create_dir_all(folder.join("fd")).expect("a folder");
        fs::create_dir_all(folder.join("fdinfo")).expect("a folder");
        let link = folder.join("fd").join(file.to_string());
        if !link.is_symlink() {
            std::os::unix::fs::symlink("/dev/dri/renderD128", link).expect("a link");
        }
        fs::write(folder.join("fdinfo").join(file.to_string()), text).expect("a file");
    }

    // Mistake caught: the use of a program given to every child that inherited its open files, and
    // the card shown busier than it was, or the first reading of a program taken for its use since
    // it started.
    #[test]
    #[cfg(unix)]
    #[cfg_attr(miri, ignore)]
    fn a_card_that_a_child_inherited_counts_once_for_the_program_that_opened_it() {
        let root = tempfile::tempdir().expect("a folder");
        let busy = |nanoseconds: u64| {
            format!(
                "drm-client-id:\t5\ndrm-pdev:\t0000:0a:00.0\ndrm-resident-vram:\t8 KiB\ndrm-engine-gfx:\t{nanoseconds} ns\n"
            )
        };
        // The child has the lower process id, as happens when the numbers start over.
        for pid in [30, 20] {
            open_card(root.path(), pid, 7, &busy(9_000_000_000));
        }
        let mut processes = [process(20, 200), process(30, 100)];
        let mut details = Details::new(root.path().to_path_buf());
        let start = Instant::now();
        let mut out = Vec::new();
        details.read(&mut processes, start, &mut out);
        assert!(
            out.is_empty(),
            "one reading says nothing about the time between two"
        );
        assert_eq!(processes[1].details.gpu_memory_bytes, Some(8 * 1024));

        for pid in [30, 20] {
            open_card(root.path(), pid, 7, &busy(9_500_000_000));
        }
        let [_, engines] = details.read(&mut processes, start + Duration::from_secs(1), &mut out);
        assert_eq!(processes[1].gpu_percent, Some(50.0));
        assert_eq!(processes[0].gpu_percent, None);
        assert_eq!(processes[0].details.gpu_memory_bytes, None);
        assert_eq!(
            out,
            [Observation {
                quantity: Quantity::GpuEngineUtil,
                label: Some("3D".to_owned()),
                value: 50.0,
            }]
        );
        assert_eq!(
            engines.provides,
            [Quantity::GpuEngineUtil],
            "a driver that says nothing about evicted memory provides none"
        );
    }

    // Mistake caught: everything a process read since it started given as the rate of its first
    // tick, or a new process compared with the one that had its number before.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn rates_need_two_readings_of_the_same_process() {
        let root = tempfile::tempdir().expect("a folder");
        let folder = root.path().join("proc/40");
        fs::create_dir_all(&folder).expect("a folder");
        fs::write(folder.join("stat"), "40 (x) S 1 1 1 0 -1 0 0 0 10 0").expect("a file");
        fs::write(folder.join("status"), "VmSwap:\t4 kB\n").expect("a file");
        fs::write(folder.join("io"), "rchar: 3000\nread_bytes: 1000\n").expect("a file");
        let mut details = Details::new(root.path().to_path_buf());
        let start = Instant::now();
        let mut processes = [process(40, 100)];
        details.read(&mut processes, start, &mut Vec::new());
        assert_eq!(processes[0].details.disk_read, None);
        assert_eq!(processes[0].details.swap_bytes, Some(4096));

        fs::write(folder.join("stat"), "40 (x) S 1 1 1 0 -1 0 0 0 16 0").expect("a file");
        fs::write(folder.join("io"), "rchar: 9000\nread_bytes: 5000\n").expect("a file");
        details.read(
            &mut processes,
            start + Duration::from_secs(2),
            &mut Vec::new(),
        );
        assert_eq!(processes[0].details.disk_read, Some(2000.0));
        assert_eq!(processes[0].details.io_read, Some(3000.0));
        assert_eq!(processes[0].details.major_faults, Some(3.0));
        assert_eq!(processes[0].details.disk_write, None, "never counted");

        let mut reused = [process(40, 999)];
        fs::write(folder.join("io"), "read_bytes: 9000\n").expect("a file");
        details.read(&mut reused, start + Duration::from_secs(4), &mut Vec::new());
        assert_eq!(reused[0].details.disk_read, None);
    }
}
