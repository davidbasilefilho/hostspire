//! The stateful sampler: one [`Tick`] of readings and processes each time it is called.

use std::ffi::OsStr;
use std::path::Path;
use std::time::{Duration, Instant};

use sysinfo::{
    CpuRefreshKind, DiskRefreshKind, Disks, Gpus, MINIMUM_CPU_UPDATE_INTERVAL, MemoryRefreshKind,
    Networks, System,
};

use crate::os;
use crate::source::{Context, ForegroundSource, GpuLabels, Source};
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
}

impl Default for SamplerConfig {
    fn default() -> Self {
        SamplerConfig {
            slow_interval: Duration::from_secs(60),
            working_directory_of: Vec::new(),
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
    labels: GpuLabels,
    last_tick: Option<Instant>,
    last_cpu_refresh: Instant,
    last_slow: Option<Instant>,
    previous_disk: Option<(u64, u64)>,
    previous_network: Option<(u64, u64)>,
    logical_cores: usize,
    swap_total_bytes: u64,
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
            crate::sysinfo_processes::refresh(&mut system, true);
            system
        });
        let disks = Disks::new_with_refreshed_list_specifics(
            DiskRefreshKind::nothing().with_io_usage().with_storage(),
        );
        let networks = Networks::new_with_refreshed_list();
        let gpus = Gpus::new_with_refreshed_list();
        let logical_cores = system.as_ref().map_or(0, |system| system.cpus().len());
        Sampler {
            config,
            system: system.map_err(|error| error.to_string()),
            disks: disks.map_err(|error| error.to_string()),
            networks: networks.map_err(|error| error.to_string()),
            gpus: gpus.map_err(|error| error.to_string()),
            extra: os::sources(),
            foreground: os::foreground(),
            labels: GpuLabels::default(),
            last_tick: None,
            last_cpu_refresh: Instant::now(),
            last_slow: None,
            previous_disk: None,
            previous_network: None,
            logical_cores,
            swap_total_bytes: 0,
            #[cfg(windows)]
            processes: os::processes::Processes::new(),
        }
    }

    /// Turns on the measurements that cost resources while they run, such as the frame rate
    /// of the AMD driver. Turn them on while a game is in the foreground and off afterwards.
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
        let mut context = Context {
            swap_total_bytes: self.swap_total_bytes,
            gpus: &mut self.labels,
        };
        for source in &mut self.extra {
            sources.push(source.read(&mut context, &mut out));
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
        self.swap_total_bytes = swap_total;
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
            crate::sysinfo_processes::list(
                system,
                cpu_ready,
                self.logical_cores,
                &self.config.working_directory_of,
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

        let (mut read, mut written) = (0u64, 0u64);
        for disk in disks.iter() {
            let usage = disk.usage();
            read = read.saturating_add(usage.total_read_bytes);
            written = written.saturating_add(usage.total_written_bytes);
        }
        let current = (read, written);
        // A total that went down means a disk disappeared; that tick has no rate.
        if let (Some(previous), Some(elapsed)) = (self.previous_disk, elapsed)
            && current.0 >= previous.0
            && current.1 >= previous.1
            && !elapsed.is_zero()
        {
            let seconds = elapsed.as_secs_f64();
            out.extend(Observation::new(
                Quantity::DiskRead,
                None,
                (current.0 - previous.0) as f64 / seconds,
            ));
            out.extend(Observation::new(
                Quantity::DiskWrite,
                None,
                (current.1 - previous.1) as f64 / seconds,
            ));
        }
        self.previous_disk = Some(current);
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
        let (mut received, mut sent) = (0u64, 0u64);
        for (name, data) in networks.iter() {
            if is_loopback(name) {
                continue;
            }
            received = received.saturating_add(data.total_received());
            sent = sent.saturating_add(data.total_transmitted());
        }
        let current = (received, sent);
        if let (Some(previous), Some(elapsed)) = (self.previous_network, elapsed)
            && current.0 >= previous.0
            && current.1 >= previous.1
            && !elapsed.is_zero()
        {
            let seconds = elapsed.as_secs_f64();
            out.extend(Observation::new(
                Quantity::NetReceive,
                None,
                (current.0 - previous.0) as f64 / seconds,
            ));
            out.extend(Observation::new(
                Quantity::NetSend,
                None,
                (current.1 - previous.1) as f64 / seconds,
            ));
        }
        self.previous_network = Some(current);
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
            let label = Some(self.labels.label(gpu.pci().bus));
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

fn is_loopback(name: &OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_lowercase();
    name == "lo" || name.starts_with("lo0") || name.contains("loopback")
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
}
