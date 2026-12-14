//! The stateful sampler: one [`Tick`] of readings and processes each time it is called.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;
use std::time::{Duration, Instant};

use sysinfo::{
    CpuRefreshKind, DiskRefreshKind, Disks, Gpus, MINIMUM_CPU_UPDATE_INTERVAL, MemoryRefreshKind,
    Networks, System,
};

use crate::fps::{FpsHelper, FpsSource};
use crate::os;
use crate::source::{Context, ForegroundSource, Source};
use crate::types::{Foreground, Observation, ProcessInfo, Quantity, SourceStatus, Tick};

/// How a [`Sampler`] behaves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplerConfig {
    /// How often the free space of volumes is read; it changes slowly and costs more to read
    /// than the other readings. The default is one minute.
    pub slow_interval: Duration,
    /// Programs whose working directory is read, as lowercase file names without the extension,
    /// such as `cargo`. The working directory is read once per process and only for these, never
    /// for every process; the list is empty by default. Windows never reads it, because it can
    /// only be read from the memory of the process, so the field has no effect there.
    pub working_directory_of: Vec<String>,
    /// The program that reads the frame rate for the sampler, which has none without it: see
    /// [`FpsHelper`]. It is empty by default, and the frame rate is read only on Windows.
    pub fps_helper: Option<FpsHelper>,
}

impl Default for SamplerConfig {
    fn default() -> Self {
        SamplerConfig {
            slow_interval: Duration::from_secs(60),
            working_directory_of: Vec::new(),
            fps_helper: None,
        }
    }
}

/// Reads the machine, tick after tick.
///
/// Rates (utilisation, throughput) need two measurements, so the first tick leaves them out
/// instead of inventing them. Every source that fails leaves out its readings and says why in
/// [`Tick::sources`]; none stops the others. A sampler can move between threads.
pub struct Sampler {
    config: SamplerConfig,
    system: Result<System, String>,
    disks: Result<Disks, String>,
    networks: Result<Networks, String>,
    gpus: Result<Gpus, String>,
    extra: Vec<Box<dyn Source>>,
    foreground: Box<dyn ForegroundSource>,
    context: Context,
    last_tick: Option<Instant>,
    last_cpu_refresh: Instant,
    last_slow: Option<Instant>,
    previous_disk: Totals,
    previous_network: Totals,
    logical_cores: usize,
    /// The processes the last list had, so that a new one has no CPU reading yet.
    #[cfg(not(windows))]
    known_processes: crate::sysinfo_processes::Known,
    /// When the graphics use of the processes was last read.
    #[cfg(not(windows))]
    last_process_gpu: Option<Instant>,
    #[cfg(windows)]
    processes: os::processes::Processes,
}

/// What `refresh_cpu_specifics` reads: the usage everywhere, and the frequency on Linux only.
///
/// Windows takes its clocks from the performance counters, and macOS is left out on purpose:
/// sysinfo 0.40.5 reads the frequency there with `sysctlbyname("hw.cpufrequency".as_ptr(), ..)`
/// (`src/unix/apple/cpu.rs`, `get_cpu_frequency`, line 206), a Rust string literal that has no
/// terminating NUL, so the system reads past its end (AddressSanitizer: global-buffer-overflow).
/// Both `init_cpus` and `CpusWrapper::refresh` reach it only when the frequency is requested,
/// so never requesting it avoids every path to the defect.
fn cpu_refresh() -> CpuRefreshKind {
    let usage = CpuRefreshKind::nothing().with_usage();
    if cfg!(target_os = "linux") {
        usage.with_frequency()
    } else {
        usage
    }
}

const MEMORY: &[Quantity] = &[Quantity::MemUsed, Quantity::MemAvailable];
const SWAP: &[Quantity] = &[Quantity::SwapUsed];
const CPU_USAGE: &[Quantity] = &[Quantity::CpuUtil, Quantity::CpuCoreUtil];
const CPU_CLOCK: &[Quantity] = &[Quantity::CpuClock, Quantity::CpuCoreClock];
const LOAD: &[Quantity] = &[Quantity::LoadAverage];
const DISK_IO: &[Quantity] = &[Quantity::DiskRead, Quantity::DiskWrite];
const DISK_SPACE: &[Quantity] = &[Quantity::DiskFree];
const NETWORK: &[Quantity] = &[Quantity::NetReceive, Quantity::NetSend];
const GPU: &[Quantity] = if cfg!(windows) {
    &[Quantity::GpuUtil]
} else {
    &[Quantity::GpuUtil, Quantity::GpuMemUsed]
};

impl Sampler {
    /// Opens every source and takes the baseline that rates are measured against. This never
    /// fails: a source that cannot be opened is reported by the first tick.
    #[must_use]
    pub fn new(config: SamplerConfig) -> Sampler {
        let system = System::new().map(|mut system| {
            system.refresh_cpu_specifics(cpu_refresh());
            #[cfg(not(windows))]
            crate::sysinfo_processes::refresh(&mut system, true, true);
            system
        });
        let disks = Disks::new_with_refreshed_list_specifics(
            DiskRefreshKind::nothing().with_io_usage().with_storage(),
        );
        let networks = Networks::new_with_refreshed_list();
        let gpus = Gpus::new_with_refreshed_list();
        let logical_cores = system.as_ref().map_or(0, |system| system.cpus().len());
        let mut extra = os::sources();
        if let Some(helper) = &config.fps_helper {
            extra.push(Box::new(FpsSource::new(helper.clone())));
        }
        // The processes of the baseline taken above are measured by the first tick.
        #[cfg(not(windows))]
        let known_processes = system
            .as_ref()
            .map(crate::sysinfo_processes::remember)
            .unwrap_or_default();
        Sampler {
            config,
            system: system.map_err(|error| error.to_string()),
            disks: disks.map_err(|error| error.to_string()),
            networks: networks.map_err(|error| error.to_string()),
            gpus: gpus.map_err(|error| error.to_string()),
            extra,
            foreground: os::foreground(),
            context: Context::default(),
            last_tick: None,
            last_cpu_refresh: Instant::now(),
            last_slow: None,
            previous_disk: Totals::new(),
            previous_network: Totals::new(),
            logical_cores,
            #[cfg(not(windows))]
            known_processes,
            #[cfg(not(windows))]
            last_process_gpu: None,
            #[cfg(windows)]
            processes: os::processes::Processes::new(),
        }
    }

    /// Turns on the measurements that cost resources while they run, such as the frame rate
    /// of the AMD driver, which runs in a helper process for as long as it is on (see
    /// [`FpsHelper`]). Turn them on while a game is in the foreground and off afterwards: each
    /// change starts or ends a process, so the caller does not make one at every flicker of the
    /// foreground.
    pub fn set_fps_tracking(&mut self, on: bool) {
        for source in &mut self.extra {
            source.set_fps_tracking(on);
        }
    }

    /// Reads everything once.
    pub fn tick(&mut self) -> Tick {
        let now = Instant::now();
        let elapsed = self.last_tick.map(|last| now.duration_since(last));
        self.last_tick = Some(now);
        let cpu_ready = now.duration_since(self.last_cpu_refresh) >= MINIMUM_CPU_UPDATE_INTERVAL;
        let slow_due = self
            .last_slow
            .is_none_or(|last| now.duration_since(last) >= self.config.slow_interval);
        let mut out = Vec::with_capacity(96);
        let mut sources = Vec::with_capacity(16);

        let processes = self.read_system(cpu_ready, now, &mut out, &mut sources);
        self.read_disks(elapsed, slow_due, &mut out, &mut sources);
        self.read_network(elapsed, &mut out, &mut sources);
        self.read_gpus(&mut out, &mut sources);
        if slow_due {
            self.last_slow = Some(now);
        }
        self.context.slow_due = slow_due;
        for source in &mut self.extra {
            sources.push(source.read(&mut self.context, &mut out));
        }
        let foreground = match self.foreground.pid() {
            Ok(Some(pid)) => {
                sources.push(SourceStatus::working("foreground", &[]));
                processes
                    .iter()
                    .find(|process| process.pid == pid)
                    .map(|process| Foreground {
                        pid,
                        name: process.name.clone(),
                    })
            }
            Ok(None) => {
                sources.push(SourceStatus::working("foreground", &[]));
                None
            }
            Err(reason) => {
                sources.push(SourceStatus::unavailable("foreground", &[], reason));
                None
            }
        };
        Tick {
            elapsed,
            observations: out,
            processes,
            foreground,
            logical_cores: self.logical_cores,
            sources,
        }
    }

    fn read_system(
        &mut self,
        cpu_ready: bool,
        now: Instant,
        out: &mut Vec<Observation>,
        sources: &mut Vec<SourceStatus>,
    ) -> Vec<ProcessInfo> {
        let system = match &mut self.system {
            Ok(system) => system,
            Err(reason) => {
                let reason = format!("the system could not be queried: {reason}");
                for (name, provides) in [
                    ("memory", MEMORY),
                    ("swap", SWAP),
                    ("cpu.usage", CPU_USAGE),
                    ("cpu.clock", CPU_CLOCK),
                    ("cpu.load", LOAD),
                    ("processes", &[]),
                ] {
                    sources.push(SourceStatus::unavailable(name, provides, reason.clone()));
                }
                return Vec::new();
            }
        };

        system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram().with_swap());
        let total = system.total_memory();
        let available = system.available_memory();
        if total > 0 && available <= total {
            out.extend(Observation::new(
                Quantity::MemUsed,
                None,
                (total - available) as f64,
            ));
            out.extend(Observation::new(
                Quantity::MemAvailable,
                None,
                available as f64,
            ));
            sources.push(SourceStatus::working("memory", MEMORY));
        } else {
            sources.push(SourceStatus::unavailable(
                "memory",
                MEMORY,
                "the system reports no usable memory figures",
            ));
        }
        let swap_total = system.total_swap();
        #[cfg(windows)]
        {
            self.context.swap_total_bytes = swap_total;
        }
        if cfg!(windows) {
            // The page file counter reports it; see `PageFileSource`.
        } else if swap_total > 0 && system.used_swap() <= swap_total {
            out.extend(Observation::new(
                Quantity::SwapUsed,
                None,
                system.used_swap() as f64,
            ));
            sources.push(SourceStatus::working("swap", SWAP));
        } else {
            sources.push(SourceStatus::unavailable(
                "swap",
                SWAP,
                "no swap or page file is configured",
            ));
        }

        if cpu_ready {
            system.refresh_cpu_specifics(cpu_refresh());
            self.last_cpu_refresh = now;
            out.extend(Observation::new(
                Quantity::CpuUtil,
                None,
                f64::from(system.global_cpu_usage()).clamp(0.0, 100.0),
            ));
            for (index, cpu) in system.cpus().iter().enumerate() {
                out.extend(Observation::new(
                    Quantity::CpuCoreUtil,
                    Some(index.to_string()),
                    f64::from(cpu.usage()).clamp(0.0, 100.0),
                ));
            }
        }
        sources.push(SourceStatus::working("cpu.usage", CPU_USAGE));

        // Windows reports one fixed frequency here; its real clocks come from the counters.
        if cfg!(windows) {
            sources.push(SourceStatus::unavailable(
                "cpu.clock",
                CPU_CLOCK,
                "the power manager reports only the base frequency; the performance counters provide the clock",
            ));
        } else if cfg!(target_os = "macos") {
            sources.push(SourceStatus::unavailable(
                "cpu.clock",
                CPU_CLOCK,
                "not read on macOS: the library that reads it passes the system an unterminated name in the pinned version",
            ));
        } else {
            let clocks: Vec<f64> = system
                .cpus()
                .iter()
                .map(|cpu| cpu.frequency() as f64)
                .collect();
            // A frequency of zero is what the library returns when it cannot read one.
            if cpu_ready && !clocks.is_empty() && clocks.iter().all(|clock| *clock > 0.0) {
                for (index, clock) in clocks.iter().enumerate() {
                    out.extend(Observation::new(
                        Quantity::CpuCoreClock,
                        Some(index.to_string()),
                        *clock,
                    ));
                }
                let mean = clocks.iter().sum::<f64>() / clocks.len() as f64;
                out.extend(Observation::new(Quantity::CpuClock, None, mean));
                sources.push(SourceStatus::working("cpu.clock", CPU_CLOCK));
            } else if cpu_ready {
                sources.push(SourceStatus::unavailable(
                    "cpu.clock",
                    CPU_CLOCK,
                    "the system does not report CPU frequencies",
                ));
            } else {
                sources.push(SourceStatus::working("cpu.clock", CPU_CLOCK));
            }
        }

        if cfg!(windows) {
            sources.push(SourceStatus::unavailable(
                "cpu.load",
                LOAD,
                "Windows has no load average",
            ));
        } else {
            match System::load_average() {
                Ok(load) => {
                    out.extend(Observation::new(Quantity::LoadAverage, None, load.one));
                    sources.push(SourceStatus::working("cpu.load", LOAD));
                }
                Err(error) => sources.push(SourceStatus::unavailable(
                    "cpu.load",
                    LOAD,
                    error.to_string(),
                )),
            }
        }

        #[cfg(not(windows))]
        {
            sources.push(SourceStatus::working("processes", &[]));
            let gpu_due = cpu_ready
                && self.last_process_gpu.is_none_or(|last| {
                    now.duration_since(last) >= crate::sysinfo_processes::GPU_INTERVAL
                });
            if gpu_due {
                self.last_process_gpu = Some(now);
            }
            crate::sysinfo_processes::list(
                system,
                cpu_ready,
                gpu_due,
                self.logical_cores,
                &self.config.working_directory_of,
                &mut self.known_processes,
            )
        }
        #[cfg(windows)]
        {
            // Windows lists processes without opening them; see `windows::processes`.
            let (processes, statuses) = self.processes.list(self.logical_cores);
            sources.extend(statuses);
            processes
        }
    }

    fn read_disks(
        &mut self,
        elapsed: Option<Duration>,
        slow_due: bool,
        out: &mut Vec<Observation>,
        sources: &mut Vec<SourceStatus>,
    ) {
        let disks = match &mut self.disks {
            Ok(disks) => disks,
            Err(reason) => {
                sources.push(SourceStatus::unavailable(
                    "disk.io",
                    DISK_IO,
                    reason.clone(),
                ));
                sources.push(SourceStatus::unavailable(
                    "disk.space",
                    DISK_SPACE,
                    reason.clone(),
                ));
                return;
            }
        };
        let mut refresh = DiskRefreshKind::nothing().with_io_usage();
        if slow_due {
            refresh = refresh.with_storage();
        }
        disks.refresh_specifics(true, refresh);

        // One set of counters per device, however many times it is mounted, and per device so that
        // one that appears (a drive plugged in) or goes away does not bend the rate of the others.
        let mut current = Totals::new();
        for disk in disks.iter() {
            if let Some(device) = disk_key(disk.name(), disk.mount_point()) {
                let usage = disk.usage();
                current.insert(device, (usage.total_read_bytes, usage.total_written_bytes));
            }
        }
        if let Some(elapsed) = elapsed
            && !elapsed.is_zero()
            && let Some((read, written)) = moved_since(&self.previous_disk, &current)
        {
            let seconds = elapsed.as_secs_f64();
            out.extend(Observation::new(
                Quantity::DiskRead,
                None,
                read as f64 / seconds,
            ));
            out.extend(Observation::new(
                Quantity::DiskWrite,
                None,
                written as f64 / seconds,
            ));
        }
        self.previous_disk = current;
        sources.push(SourceStatus::working("disk.io", DISK_IO));

        if slow_due {
            for disk in disks.iter() {
                if disk.total_space() == 0 {
                    continue;
                }
                out.extend(Observation::new(
                    Quantity::DiskFree,
                    Some(volume_label(disk.mount_point())),
                    disk.available_space() as f64,
                ));
            }
        }
        sources.push(SourceStatus::working("disk.space", DISK_SPACE));
    }

    fn read_network(
        &mut self,
        elapsed: Option<Duration>,
        out: &mut Vec<Observation>,
        sources: &mut Vec<SourceStatus>,
    ) {
        let networks = match &mut self.networks {
            Ok(networks) => networks,
            Err(reason) => {
                sources.push(SourceStatus::unavailable("net", NETWORK, reason.clone()));
                return;
            }
        };
        networks.refresh(true);
        // Physical interfaces only: a container bridge, its virtual ends, a tunnel and a VPN
        // carry the traffic of a physical interface again, so adding them counts it twice.
        let mut current = Totals::new();
        for (name, data) in networks.iter() {
            let name = name.to_string_lossy();
            if !is_virtual_interface(&name) {
                current.insert(
                    name.into_owned(),
                    (data.total_received(), data.total_transmitted()),
                );
            }
        }
        if let Some(elapsed) = elapsed
            && !elapsed.is_zero()
            && let Some((received, sent)) = moved_since(&self.previous_network, &current)
        {
            let seconds = elapsed.as_secs_f64();
            out.extend(Observation::new(
                Quantity::NetReceive,
                None,
                received as f64 / seconds,
            ));
            out.extend(Observation::new(
                Quantity::NetSend,
                None,
                sent as f64 / seconds,
            ));
        }
        self.previous_network = current;
        sources.push(SourceStatus::working("net", NETWORK));
    }

    fn read_gpus(&mut self, out: &mut Vec<Observation>, sources: &mut Vec<SourceStatus>) {
        let gpus = match &mut self.gpus {
            Ok(gpus) => gpus,
            Err(reason) => {
                sources.push(SourceStatus::unavailable("gpu.usage", GPU, reason.clone()));
                return;
            }
        };
        gpus.refresh(true);
        let mut listed: Vec<_> = gpus.into_iter().collect();
        // Seeding in bus order keeps the labels the same from one run to the next.
        listed.sort_by(|a, b| a.pci().cmp(b.pci()));
        for gpu in listed {
            let label = Some(self.context.gpus.label(gpu.pci().bus));
            if let Some(usage) = gpu.usage() {
                out.extend(Observation::new(
                    Quantity::GpuUtil,
                    label.clone(),
                    f64::from(usage).clamp(0.0, 100.0),
                ));
            }
            // On Windows the library reports the memory used by this process alone, so the
            // vendor sources provide it for the whole adapter.
            if !cfg!(windows)
                && let Some(used) = gpu.used_memory()
            {
                out.extend(Observation::new(Quantity::GpuMemUsed, label, used as f64));
            }
        }
        sources.push(SourceStatus::working("gpu.usage", GPU));
    }
}

/// Whether the file name of a program, with or without `.exe`, is one of `wanted`, which are
/// lowercase names without extension. The comparison ignores case.
#[cfg(any(not(windows), test))]
pub(crate) fn is_named(wanted: &[String], name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    wanted
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(stem))
}

/// `C:` for `C:\`, the mount point elsewhere.
pub(crate) fn volume_label(mount_point: &Path) -> String {
    let text = mount_point.to_string_lossy();
    let trimmed = text.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// What a device or an interface has moved so far, by name: the bytes in and out, or read and
/// written.
type Totals = HashMap<String, (u64, u64)>;

/// What moved between two readings, summed over the names in both. A name that is only in
/// `current` (a device or an interface that appeared) has no earlier reading, so it adds
/// nothing in its first tick instead of its whole history in one; a name whose counter went down
/// (the device was reset) adds nothing either. `None` when no name is in both.
fn moved_since(previous: &Totals, current: &Totals) -> Option<(u64, u64)> {
    let mut seen = false;
    let (mut first, mut second) = (0u64, 0u64);
    for (name, now) in current {
        let Some(before) = previous.get(name) else {
            continue;
        };
        seen = true;
        if now.0 >= before.0 && now.1 >= before.1 {
            first = first.saturating_add(now.0 - before.0);
            second = second.saturating_add(now.1 - before.1);
        }
    }
    seen.then_some((first, second))
}

/// The key of a disk's counters: the device, so that a device mounted more than once (bind
/// mounts, subvolumes) counts once; or `None` for a device that is a file or memory
/// (a loop device of a snap or an image, a RAM disk) whose traffic is already in the device
/// that holds it. Windows has the volume's mount point, because the name there is a label that
/// two volumes can share.
fn disk_key(name: &OsStr, mount_point: &Path) -> Option<String> {
    if cfg!(windows) {
        return Some(mount_point.to_string_lossy().into_owned());
    }
    let name = name.to_string_lossy();
    if ["/dev/loop", "/dev/ram", "/dev/zram"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
    {
        return None;
    }
    Some(if name.is_empty() {
        mount_point.to_string_lossy().into_owned()
    } else {
        name.into_owned()
    })
}

/// Whether an interface is not a physical one: the loopback, a container or virtual machine
/// bridge, a pair of virtual ends, a tunnel, a VPN or a Hyper-V switch. On Linux the kernel
/// itself says so (`/sys/devices/virtual/net`); elsewhere the names do.
fn is_virtual_interface(name: &str) -> bool {
    is_virtual_name(name) || listed_by_the_system_as_virtual(name)
}

#[cfg(target_os = "linux")]
fn listed_by_the_system_as_virtual(name: &str) -> bool {
    Path::new("/sys/devices/virtual/net").join(name).exists()
}

#[cfg(not(target_os = "linux"))]
fn listed_by_the_system_as_virtual(_name: &str) -> bool {
    false
}

/// Names that are numbered (`tun0`, `lo0`): the number follows at once, so that `tunnelbear`
/// is not one.
const NUMBERED_VIRTUAL: &[&str] = &[
    "lo", "tun", "tap", "wg", "utun", "gif", "stf", "ap", "anpi", "llw", "awdl", "bridge", "dummy",
    "ifb", "sit", "gre",
];
/// Names that begin so, whatever follows.
const PREFIXED_VIRTUAL: &[&str] = &[
    "docker",
    "veth",
    "br-",
    "virbr",
    "vboxnet",
    "vmnet",
    "vnet",
    "tailscale",
    "zt",
    "cni",
    "flannel",
    "cali",
    "podman",
    "lxc",
    "lxd",
    "macvtap",
];
/// Names that hold these words: the friendly names Windows gives.
const NAMED_VIRTUAL: &[&str] = &[
    "loopback",
    "vethernet",
    "virtual",
    "vpn",
    "tunnel",
    "hyper-v",
    "vmware",
    "virtualbox",
    "wireguard",
    "tailscale",
    "tap-windows",
    "teredo",
    "isatap",
    "wsl",
    "docker",
];

fn is_virtual_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    NUMBERED_VIRTUAL.iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
    }) || PREFIXED_VIRTUAL
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || NAMED_VIRTUAL.iter().any(|word| name.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: matching by prefix or substring would ask the system for the working
    // directory of unrelated programs, which the privacy rule limits to the named ones.
    #[test]
    fn only_the_named_programs_match_whatever_their_case_or_extension() {
        let wanted = vec!["cargo".to_owned(), "msbuild".to_owned()];
        assert!(is_named(&wanted, "cargo"));
        assert!(is_named(&wanted, "Cargo.EXE"));
        assert!(is_named(&wanted, "MSBuild.exe"));
        assert!(!is_named(&wanted, "cargo-watch"));
        assert!(!is_named(&wanted, "mycargo.exe"));
        assert!(!is_named(&[], "cargo"));
    }

    fn totals(entries: &[(&str, u64, u64)]) -> Totals {
        entries
            .iter()
            .map(|(name, first, second)| ((*name).to_owned(), (*first, *second)))
            .collect()
    }

    // Mistake caught: a device that appears (a drive plugged in, an interface that comes up)
    // adding its whole history to the rate of one tick, a device that goes away or is reset
    // making the rate of the others vanish, and nothing at all measured on the first tick.
    #[test]
    fn a_device_that_appears_or_goes_away_does_not_bend_the_rate_of_the_others() {
        let before = totals(&[("a", 100, 10), ("b", 500, 50)]);
        let now = totals(&[("a", 160, 30), ("b", 500, 50)]);
        assert_eq!(moved_since(&before, &now), Some((60, 20)));

        let plugged = totals(&[
            ("a", 160, 30),
            ("b", 500, 50),
            ("new", 9_000_000, 9_000_000),
        ]);
        assert_eq!(moved_since(&before, &plugged), Some((60, 20)));

        let unplugged = totals(&[("a", 160, 30)]);
        assert_eq!(moved_since(&before, &unplugged), Some((60, 20)));

        let reset = totals(&[("a", 160, 30), ("b", 1, 1)]);
        assert_eq!(moved_since(&before, &reset), Some((60, 20)));

        assert_eq!(moved_since(&Totals::new(), &now), None);
        assert_eq!(moved_since(&before, &totals(&[("c", 1, 1)])), None);
    }

    // Mistake caught: the traffic of a container bridge, a tunnel or a VPN added to that of the
    // physical interface it travels over, doubling the rate.
    #[test]
    fn only_physical_interfaces_are_counted() {
        for virtual_name in [
            "lo",
            "lo0",
            "Loopback Pseudo-Interface 1",
            "docker0",
            "veth1a2b3c",
            "br-0f9e8d7c",
            "virbr0",
            "tun0",
            "wg0",
            "tailscale0",
            "utun3",
            "awdl0",
            "bridge0",
            "vEthernet (Default Switch)",
            "Wi-Fi Direct Virtual Adapter",
            "Local Area Connection* 2 VPN",
        ] {
            assert!(is_virtual_name(virtual_name), "{virtual_name} is virtual");
        }
        for physical_name in [
            "eth0",
            "eno1",
            "enp3s0",
            "wlan0",
            "wlp2s0",
            "en0",
            "Ethernet",
            "Ethernet 2",
            "Wi-Fi",
            "lomond0",
        ] {
            assert!(!is_virtual_name(physical_name), "{physical_name} is not");
        }
    }

    // Mistake caught: a disk mounted twice, or a snap's loop device, counted as traffic of the
    // machine twice over.
    #[test]
    #[cfg(not(windows))]
    fn a_device_is_one_key_and_a_loop_device_is_none() {
        let mount = Path::new("/mnt/data");
        assert_eq!(
            disk_key(OsStr::new("/dev/nvme0n1p2"), mount).as_deref(),
            Some("/dev/nvme0n1p2")
        );
        assert_eq!(
            disk_key(OsStr::new("/dev/loop3"), Path::new("/snap/x")),
            None
        );
        assert_eq!(disk_key(OsStr::new("/dev/zram0"), Path::new("/")), None);
        assert_eq!(
            disk_key(OsStr::new(""), mount).as_deref(),
            Some("/mnt/data")
        );
    }
}
