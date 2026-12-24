//! macOS sources: `sysinfo` components, `pmset`, `lsappinfo`, `system_profiler` and the crash
//! report folders. Output parsers are separate from the commands, so fixtures test them on any
//! system.

pub(crate) mod service;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sysinfo::Components;
use time::OffsetDateTime;

use crate::command;
use crate::events::{EventClass, EventRead, Level, RawEvent};
use crate::inventory::{
    DiskInfo, DisplayInfo, GpuInfo, InventoryPart, InventoryReport, SoftwareInfo, tidy_software,
};
use crate::session::{SessionError, Stop};
use crate::source::{Context, ForegroundSource, Missing, Source};
use crate::types::{Diagnostic, Observation, Quantity, SourceStatus};

const TIMEOUT: Duration = Duration::from_secs(20);
/// `system_profiler` can take several seconds on a first call.
const PROFILER_TIMEOUT: Duration = Duration::from_secs(60);

/// Which quantity a `sysinfo` component is, from its label. Die and CPU sensors are the CPU, GPU
/// sensors the GPU, and the rest are listed by label.
pub(crate) fn classify_component(label: &str) -> (Quantity, Option<String>) {
    let lower = label.to_ascii_lowercase();
    if lower.contains("gpu") {
        (Quantity::GpuTemp, None)
    } else if lower.contains("cpu") || lower.contains("tdie") || lower.contains("die") {
        (Quantity::CpuTemp, None)
    } else {
        (Quantity::SensorTemp, Some(label.trim().to_owned()))
    }
}

/// Temperatures from the system's thermal sensors; the hottest die sensor is the CPU reading.
pub(crate) struct Sensors {
    components: Option<Components>,
}

const SENSORS: &[Quantity] = &[Quantity::CpuTemp, Quantity::GpuTemp, Quantity::SensorTemp];

impl Sensors {
    pub(crate) fn new() -> Sensors {
        Sensors {
            components: Components::new_with_refreshed_list().ok(),
        }
    }
}

/// Keeps the hottest value per reading and label, drops implausible ones.
pub(crate) fn hottest(readings: impl IntoIterator<Item = (String, f32)>) -> Vec<Observation> {
    let mut best: Vec<(Quantity, Option<String>, f64)> = Vec::new();
    for (label, celsius) in readings {
        let celsius = f64::from(celsius);
        if !(-40.0..=150.0).contains(&celsius) {
            continue;
        }
        let (quantity, sensor) = classify_component(&label);
        let label = match quantity {
            Quantity::GpuTemp => Some("gpu0".to_owned()),
            _ => sensor,
        };
        match best
            .iter_mut()
            .find(|(q, l, _)| *q == quantity && *l == label)
        {
            Some(entry) => entry.2 = entry.2.max(celsius),
            None => best.push((quantity, label, celsius)),
        }
    }
    best.into_iter()
        .filter_map(|(q, l, v)| Observation::new(q, l, v))
        .collect()
}

impl Source for Sensors {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let Some(components) = self.components.as_mut() else {
            return SourceStatus::unavailable(
                "macos.sensors",
                SENSORS,
                "the system lists no thermal sensor",
            );
        };
        components.refresh(false);
        let readings: Vec<(String, f32)> = components
            .iter()
            .filter_map(|component| Some((component.label().to_owned(), component.temperature()?)))
            .collect();
        let observations = hottest(readings);
        if observations.is_empty() {
            return SourceStatus::unavailable(
                "macos.sensors",
                SENSORS,
                "no thermal sensor returned a reading",
            );
        }
        out.extend(observations);
        SourceStatus::working("macos.sensors", SENSORS)
    }
}

/// The charge in percent from `pmset -g batt`, or `None` when there is no battery.
pub(crate) fn parse_pmset(text: &str) -> Option<f64> {
    let line = text.lines().find(|line| line.contains("InternalBattery"))?;
    let percent = line.split('%').next()?;
    let digits: String = percent
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits
        .parse::<f64>()
        .ok()
        .filter(|charge| (0.0..=100.0).contains(charge))
}

/// Battery charge. Each reading starts `pmset`, so the charge is read once in a slow interval, not
/// on every tick; and a machine that has no battery is asked once, because that does not change.
pub(crate) struct Battery {
    /// What the last reading said, said again between readings.
    last: Option<SourceStatus>,
    /// Whether `pmset` listed no battery.
    absent: bool,
}

const BATTERY: &[Quantity] = &[Quantity::BatteryCharge];

impl Battery {
    pub(crate) fn new() -> Battery {
        Battery {
            last: None,
            absent: false,
        }
    }

    /// Reads the charge with `ask`, which gives what `pmset -g batt` printed, when one is due.
    fn read_with(
        &mut self,
        slow_due: bool,
        ask: impl FnOnce() -> Result<String, String>,
        out: &mut Vec<Observation>,
    ) -> SourceStatus {
        if let Some(last) = &self.last
            && (self.absent || !slow_due)
        {
            return last.clone();
        }
        let status = match ask() {
            Ok(text) => match parse_pmset(&text) {
                Some(charge) => {
                    out.extend(Observation::new(Quantity::BatteryCharge, None, charge));
                    SourceStatus::working("macos.battery", BATTERY)
                }
                None => {
                    self.absent = true;
                    SourceStatus::unavailable(
                        "macos.battery",
                        BATTERY,
                        "this machine has no battery",
                    )
                }
            },
            Err(reason) => SourceStatus::unavailable("macos.battery", BATTERY, reason),
        };
        self.last = Some(status.clone());
        status
    }
}

impl Source for Battery {
    fn read(&mut self, context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        self.read_with(
            context.slow_due,
            || {
                let output = command::run(Path::new("/usr/bin/pmset"), &["-g", "batt"], TIMEOUT)?;
                if output.success {
                    Ok(output.stdout)
                } else {
                    Err("pmset did not answer".to_owned())
                }
            },
            out,
        )
    }
}

/// The process id in `"pid"=1234` as printed by `lsappinfo info -only pid`.
pub(crate) fn parse_lsappinfo_pid(text: &str) -> Option<u32> {
    text.split('=')
        .nth(1)?
        .trim()
        .trim_matches('"')
        .parse()
        .ok()
}

/// The application serial number (`ASN:...`) printed by `lsappinfo front`.
pub(crate) fn parse_lsappinfo_front(text: &str) -> Option<String> {
    let asn = text.trim();
    (asn.starts_with("ASN:")
        && asn
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | 'x')))
    .then(|| asn.to_owned())
}

/// The foreground application, one `lsappinfo front` per tick. The process of an application
/// serial number does not change while the application runs, so it is asked for once for each
/// number and kept; a second program is started only when the application in front changes.
struct Foreground {
    known: Option<(String, u32)>,
}

/// The process of `asn`: the one kept for it, or what `lookup` finds, which is then kept.
fn process_of(
    known: &mut Option<(String, u32)>,
    asn: &str,
    lookup: impl FnOnce() -> Result<Option<u32>, String>,
) -> Result<Option<u32>, String> {
    if let Some((kept, pid)) = known
        && kept == asn
    {
        return Ok(Some(*pid));
    }
    let pid = lookup()?;
    *known = pid.map(|pid| (asn.to_owned(), pid));
    Ok(pid)
}

impl ForegroundSource for Foreground {
    fn pid(&mut self) -> Result<Option<u32>, String> {
        let program = Path::new("/usr/bin/lsappinfo");
        let front = command::run(program, &["front"], TIMEOUT)?;
        let Some(asn) = parse_lsappinfo_front(&front.stdout) else {
            return Ok(None);
        };
        process_of(&mut self.known, &asn, || {
            let info = command::run(program, &["info", "-only", "pid", &asn], TIMEOUT)?;
            Ok(parse_lsappinfo_pid(&info.stdout))
        })
    }
}

pub(crate) fn sources() -> Vec<Box<dyn Source>> {
    vec![
        Box::new(Sensors::new()),
        Box::new(Battery::new()),
        Box::new(Missing::new(
            "macos.frames",
            &[Quantity::Fps],
            "macOS tells only a program that may record the screen about the frames that others show, and hostspire does not ask for that",
        )),
        Box::new(Missing::new(
            "macos.disk",
            &[
                Quantity::DiskReadLatency,
                Quantity::DiskWriteLatency,
                Quantity::DiskQueue,
            ],
            "macOS keeps the time and the count of disk operations in the IOKit registry of the storage drivers, which hostspire does not read yet, and no queue length at all",
        )),
        Box::new(Missing::new(
            "macos.faults",
            &[Quantity::HardFaults],
            "macOS counts page-ins in the statistics of the virtual memory manager (host_statistics64), which hostspire does not read yet",
        )),
        Box::new(Missing::new(
            "macos.memory",
            &[
                Quantity::CompressedFaults,
                Quantity::DirectReclaims,
                Quantity::SwapIn,
                Quantity::SwapOut,
                Quantity::SwapCompressed,
                Quantity::SwapRatio,
                Quantity::MemTmpfs,
                Quantity::MemShmem,
            ],
            "macOS counts its compressed memory and its swap in the statistics of the virtual memory manager (host_statistics64), which hostspire does not read yet, and keeps no files in memory by default",
        )),
        Box::new(Missing::new(
            "macos.stalls",
            &[
                Quantity::CpuStall,
                Quantity::DiskStall,
                Quantity::DiskStallFull,
                Quantity::MemStall,
                Quantity::MemStallFull,
            ],
            "macOS does not count the time that programs wait for the processor, a disk or memory",
        )),
        Box::new(Missing::new(
            "macos.interrupts",
            &[Quantity::CpuInterrupt, Quantity::CpuDpc],
            "macOS divides the time of a processor into user, system, idle and nice, and gives a program no interrupt time",
        )),
        Box::new(Missing::new(
            "macos.cpu-limit",
            &[Quantity::CpuLimit],
            "macOS gives the speed limit of the processor through its power management interface, which hostspire does not read yet",
        )),
        Box::new(Missing::new(
            "macos.gpu-memory",
            &[
                Quantity::GpuMemShared,
                Quantity::GpuMemEvicted,
                Quantity::GpuEngineUtil,
            ],
            "macOS keeps the memory and the engine use of its graphics processor in the IOKit registry of the accelerator, which hostspire does not read yet",
        )),
        Box::new(Missing::new(
            "macos.gpu",
            &[
                Quantity::GpuPower,
                Quantity::GpuPowerLimit,
                Quantity::GpuVoltage,
                Quantity::GpuMemUtil,
                Quantity::GpuClock,
                Quantity::GpuMemTemp,
                Quantity::GpuFan,
                Quantity::CpuPower,
                Quantity::CpuVoltage,
            ],
            "macOS exposes GPU and CPU power, voltage, clocks and fans only to powermetrics, which needs elevation",
        )),
    ]
}

pub(crate) fn foreground() -> Box<dyn ForegroundSource> {
    Box::new(Foreground { known: None })
}

/// The folder that the developer tools are run from: a system folder, where no project file
/// chooses a version.
pub(crate) fn probe_directory() -> Option<PathBuf> {
    Some(PathBuf::from("/usr"))
}

/// macOS ends a process with a signal, which the caller handles already: there is nothing to
/// wait for.
pub(crate) fn wait_for_session_end(_reason: &str, _stop: Stop) -> Result<(), SessionError> {
    Err(SessionError::NotNeeded)
}

/// Value of `key:` in `sw_vers` output.
pub(crate) fn parse_sw_vers(text: &str, key: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn text(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)?
        .as_str()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// What `system_profiler SPHardwareDataType -json` says about the machine. The serial number and
/// hardware UUID that the same output holds are never read.
pub(crate) fn parse_hardware(json: &str) -> Option<(String, Option<String>)> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let item = value.get("SPHardwareDataType")?.as_array()?.first()?;
    Some((text(item, "machine_model")?, text(item, "boot_rom_version")))
}

/// GPUs and displays from `system_profiler SPDisplaysDataType -json`.
pub(crate) fn parse_displays(json: &str) -> (Vec<GpuInfo>, Vec<DisplayInfo>) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return (Vec::new(), Vec::new());
    };
    let (mut gpus, mut displays) = (Vec::new(), Vec::new());
    let adapters = value.get("SPDisplaysDataType").and_then(|v| v.as_array());
    for adapter in adapters.into_iter().flatten() {
        if let Some(name) = text(adapter, "sppci_model").or_else(|| text(adapter, "_name")) {
            gpus.push(GpuInfo {
                name,
                vram_bytes: None,
                driver_version: None,
            });
        }
        for display in adapter
            .get("spdisplays_ndrvs")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let resolution = text(display, "_spdisplays_resolution")
                .or_else(|| text(display, "spdisplays_resolution"));
            if let Some((width, height, hz)) = resolution.as_deref().and_then(parse_resolution) {
                displays.push(DisplayInfo {
                    name: text(display, "_name"),
                    width,
                    height,
                    refresh_hz: hz,
                });
            }
        }
    }
    (gpus, displays)
}

/// `1512 x 982 @ 120.00Hz` or `2560 x 1440 (QHD)`.
pub(crate) fn parse_resolution(text: &str) -> Option<(u32, u32, Option<f64>)> {
    let (width, rest) = text.split_once('x')?;
    let width = width.trim().parse().ok()?;
    let height_text: String = rest
        .trim()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let height = height_text.parse().ok()?;
    let hz = rest.split_once('@').and_then(|(_, tail)| {
        tail.trim()
            .trim_end_matches("Hz")
            .trim()
            .parse::<f64>()
            .ok()
    });
    Some((width, height, hz))
}

/// Disks from `system_profiler SPNVMeDataType SPSerialATADataType -json`: model and size only.
pub(crate) fn parse_storage(json: &str) -> Vec<DiskInfo> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let mut disks = Vec::new();
    for (key, kind) in [("SPNVMeDataType", "NVMe"), ("SPSerialATADataType", "SSD")] {
        for controller in value
            .get(key)
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            for item in controller
                .get("_items")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
            {
                let size = item.get("size_in_bytes").and_then(|v| v.as_u64());
                if let Some(model) = text(item, "device_model").or_else(|| text(item, "_name")) {
                    disks.push(DiskInfo {
                        model: Some(model),
                        kind: Some(kind.to_owned()),
                        size_bytes: size,
                    });
                }
            }
        }
    }
    disks
}

fn profiler(report: &mut InventoryReport, data_type: &str) -> Option<String> {
    let result = command::run(
        Path::new("/usr/sbin/system_profiler"),
        &[data_type, "-json", "-detailLevel", "mini"],
        PROFILER_TIMEOUT,
    );
    match result {
        Ok(output) if output.success => Some(output.stdout),
        Ok(_) => {
            report.note(
                "inventory",
                format!("system_profiler could not report {data_type}"),
            );
            None
        }
        Err(reason) => {
            report.note("inventory", reason);
            None
        }
    }
}

pub(crate) fn inventory(report: &mut InventoryReport) {
    match command::run(Path::new("/usr/bin/sw_vers"), &[], TIMEOUT) {
        Ok(output) if output.success => {
            let os = &mut report.inventory.os;
            if let Some(name) = parse_sw_vers(&output.stdout, "ProductName") {
                os.name = name;
            }
            os.version = parse_sw_vers(&output.stdout, "ProductVersion");
            os.build = parse_sw_vers(&output.stdout, "BuildVersion");
        }
        _ => report.note("os", "sw_vers did not answer"),
    }
    report.inventory.board.vendor = Some("Apple".to_owned());
    if let Some((model, rom)) =
        profiler(report, "SPHardwareDataType").and_then(|json| parse_hardware(&json))
    {
        report.inventory.board.model = Some(model);
        report.inventory.board.bios_version = rom;
    }
    // `profiler` has said why when it gives nothing; the lists it fills are then unreadable.
    if let Some(json) = profiler(report, "SPDisplaysDataType") {
        let (gpus, displays) = parse_displays(&json);
        report.inventory.gpus = gpus;
        report.inventory.displays = displays;
    } else {
        report.mark_unreadable(InventoryPart::Gpus);
        report.mark_unreadable(InventoryPart::Displays);
    }
    if let Some(json) = profiler(report, "SPNVMeDataType") {
        report.inventory.disks = parse_storage(&json);
    } else {
        report.mark_unreadable(InventoryPart::Disks);
    }
    report.note_unreadable(
        InventoryPart::Memory,
        "memory",
        "macOS does not list memory modules; the total comes from the system",
    );
    report.note(
        "security",
        "Secure Boot and memory integrity are not read on macOS",
    );
    match software() {
        Some(found) => report.inventory.software = found,
        None => report.note_unreadable(
            InventoryPart::Software,
            "software",
            "the applications folder could not be read",
        ),
    }
}

/// Application bundle names in `/Applications`, or `None` when the folder cannot be read; their
/// versions need the bundle metadata, which is not read.
fn software() -> Option<Vec<SoftwareInfo>> {
    let entries = fs::read_dir("/Applications").ok()?;
    let found = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".app").map(|name| SoftwareInfo {
                name: name.to_owned(),
                version: None,
            })
        })
        .collect();
    Some(tidy_software(found))
}

/// What a report's file name says: the program, the minute and the kind, without the host name.
pub(crate) struct ReportName {
    pub program: String,
    pub stamp: String,
    pub class: EventClass,
}

/// Parses `Name-2026-12-11-190504.ips` and the older `Name_2026-12-11-190504_hostname.crash`. The host
/// name part is dropped. Reports about resource use, which are no failure, are left out.
pub(crate) fn parse_report_name(file: &str) -> Option<ReportName> {
    let (stem, extension) = file.rsplit_once('.')?;
    let class = match extension {
        "panic" => EventClass::SystemCrash,
        "crash" | "ips" => EventClass::AppCrash,
        "hang" | "spin" => EventClass::AppHang,
        _ => return None,
    };
    let (program, stamp) = stem
        .char_indices()
        .filter(|(_, c)| matches!(c, '-' | '_'))
        .find_map(|(at, _)| {
            let stamp = stem.get(at + 1..at + 1 + STAMP)?;
            is_stamp(stamp).then(|| (&stem[..at], stamp))
        })?;
    if program.is_empty() || program.ends_with("_resource") {
        return None;
    }
    Some(ReportName {
        program: program.to_owned(),
        stamp: stamp.to_owned(),
        // macOS writes this report when it ends programs because memory ran out.
        class: if program == "JetsamEvent" {
            EventClass::OutOfMemory
        } else {
            class
        },
    })
}

/// The length of `2026-12-11-190504`.
const STAMP: usize = 17;

fn is_stamp(text: &str) -> bool {
    text.len() == STAMP
        && text.chars().enumerate().all(|(index, c)| {
            if matches!(index, 4 | 7 | 10) {
                c == '-'
            } else {
                c.is_ascii_digit()
            }
        })
}

fn report_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/Library/Logs/DiagnosticReports")];
    if let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
    {
        dirs.push(home.join("Library/Logs/DiagnosticReports"));
    }
    dirs
}

/// Reads the report folders; only file names and modification times are used, never contents.
pub(crate) fn events_from(dirs: &[PathBuf], since: OffsetDateTime, limit: usize) -> EventRead {
    let mut read = EventRead::default();
    let mut readable = false;
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        readable = true;
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            let Some(name) = parse_report_name(&file) else {
                continue;
            };
            let Some(at) = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .map(OffsetDateTime::from)
            else {
                continue;
            };
            if at < since {
                continue;
            }
            let (level, detail) = match name.class {
                EventClass::SystemCrash => (Level::Critical, "The system panicked".to_owned()),
                EventClass::OutOfMemory => {
                    (Level::Error, "The system ran out of memory".to_owned())
                }
                EventClass::AppHang => (
                    Level::Warning,
                    format!("{} stopped responding", name.program),
                ),
                _ => (Level::Error, format!("{} crashed", name.program)),
            };
            read.events.push(RawEvent {
                id: format!("macos/{}/{}", name.program, name.stamp),
                at,
                class: name.class,
                level,
                source: "DiagnosticReports".to_owned(),
                detail,
                executable: matches!(name.class, EventClass::AppCrash | EventClass::AppHang)
                    .then_some(name.program),
            });
        }
    }
    if !readable {
        read.diagnostics.push(Diagnostic {
            source: "events",
            reason: "the crash report folders are not readable".to_owned(),
        });
    }
    read.keep_oldest(limit);
    read
}

pub(crate) fn events(since: OffsetDateTime, limit: usize) -> EventRead {
    events_from(&report_dirs(), since, limit)
}

/// Number of file descriptors this process holds open.
pub(crate) fn open_handle_count() -> Option<usize> {
    fs::read_dir("/dev/fd").ok().map(|entries| entries.count())
}

/// macOS executables carry no product name that is read.
pub(crate) fn executable_info(_path: &Path) -> crate::executable::ExecutableInfo {
    crate::executable::ExecutableInfo::default()
}

/// Steam under the home folder; Epic has no launcher here.
pub(crate) fn game_roots() -> crate::games::GameRoots {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute());
    crate::games::GameRoots {
        steam: home.and_then(|home| {
            crate::games::first_steam(crate::games::steam_candidates_under(&home))
        }),
        epic_manifests: None,
        legendary: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thermal_sensors_become_the_hottest_cpu_and_gpu_reading_and_labelled_others() {
        let readings = vec![
            ("PMU tdie1".to_owned(), 55.0),
            ("PMU tdie2".to_owned(), 61.5),
            ("GPU MTR Temp Sensor1".to_owned(), 48.0),
            ("NAND CH0 temp".to_owned(), 33.0),
            ("PMU tdie3".to_owned(), 900.0), // garbled
        ];
        let out = hottest(readings);
        let find = |quantity, label: Option<&str>| {
            out.iter()
                .find(|o| o.quantity == quantity && o.label.as_deref() == label)
                .map(|o| o.value)
        };
        assert_eq!(find(Quantity::CpuTemp, None), Some(61.5));
        assert_eq!(find(Quantity::GpuTemp, Some("gpu0")), Some(48.0));
        assert_eq!(
            find(Quantity::SensorTemp, Some("NAND CH0 temp")),
            Some(33.0)
        );
        assert_eq!(out.len(), 3);
    }

    // Mistake caught: `pmset` started on every tick (two or three times a second), and again and
    // again on a machine that has no battery.
    #[test]
    fn the_battery_is_asked_once_in_a_slow_interval_and_a_missing_one_once() {
        let pmset = "-InternalBattery-0 (id=1)\t97%; discharging; 5:12 remaining present: true\n";
        let mut asked = 0;
        let mut battery = Battery::new();
        let mut out = Vec::new();
        let mut read = |battery: &mut Battery, slow_due: bool, text: &str| {
            let status = battery.read_with(
                slow_due,
                || {
                    asked += 1;
                    Ok(text.to_owned())
                },
                &mut out,
            );
            status.state
        };
        assert_eq!(
            read(&mut battery, true, pmset),
            crate::types::SourceState::Working
        );
        assert_eq!(
            read(&mut battery, false, pmset),
            crate::types::SourceState::Working
        );
        assert_eq!(
            read(&mut battery, false, pmset),
            crate::types::SourceState::Working
        );
        assert_eq!(
            read(&mut battery, true, pmset),
            crate::types::SourceState::Working
        );

        let mut without = Battery::new();
        read(&mut without, false, "Now drawing from 'AC Power'\n");
        read(&mut without, true, "Now drawing from 'AC Power'\n");
        read(&mut without, true, "Now drawing from 'AC Power'\n");
        // Two readings of a machine with a battery, one of one without.
        assert_eq!(asked, 3);
        assert_eq!(out.len(), 2);
    }

    // Mistake caught: a second program started on every tick to find the process of an
    // application whose serial number is the one that was asked about the tick before.
    #[test]
    fn the_process_of_the_front_application_is_asked_once_for_each_application() {
        let mut known = None;
        let mut lookups = 0;
        let mut ask = |known: &mut Option<(String, u32)>, asn: &str, pid: u32| {
            process_of(known, asn, || {
                lookups += 1;
                Ok(Some(pid))
            })
        };
        assert_eq!(ask(&mut known, "ASN:0x0-0x1:", 100), Ok(Some(100)));
        assert_eq!(ask(&mut known, "ASN:0x0-0x1:", 999), Ok(Some(100)));
        assert_eq!(ask(&mut known, "ASN:0x0-0x2:", 200), Ok(Some(200)));
        assert_eq!(ask(&mut known, "ASN:0x0-0x1:", 100), Ok(Some(100)));
        assert_eq!(lookups, 3);
    }

    #[test]
    fn command_output_is_read_into_battery_foreground_and_hardware() {
        let pmset = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=4653155)\t97%; discharging; 5:12 remaining present: true\n";
        assert_eq!(parse_pmset(pmset), Some(97.0));
        assert_eq!(parse_pmset("Now drawing from 'AC Power'\n"), None);
        assert_eq!(
            parse_lsappinfo_front("ASN:0x0-0x1c01c:\n").as_deref(),
            Some("ASN:0x0-0x1c01c:")
        );
        assert_eq!(parse_lsappinfo_front("; rm -rf /"), None);
        assert_eq!(parse_lsappinfo_pid("\"pid\"=1234\n"), Some(1234));
        let hardware = r#"{"SPHardwareDataType":[{"machine_model":"Mac15,7","boot_rom_version":"11881.1.1","serial_number":"C02SERIAL99","provisioning_UDID":"UDID-SECRET"}]}"#;
        let (model, rom) = parse_hardware(hardware).expect("hardware");
        assert_eq!(
            (model.as_str(), rom.as_deref()),
            ("Mac15,7", Some("11881.1.1"))
        );
        let displays = r#"{"SPDisplaysDataType":[{"sppci_model":"Apple M3 Pro","spdisplays_ndrvs":[{"_name":"Built-in Retina Display","_spdisplays_resolution":"1512 x 982 @ 120.00Hz"}]}]}"#;
        let (gpus, screens) = parse_displays(displays);
        assert_eq!(gpus[0].name, "Apple M3 Pro");
        assert_eq!(
            (screens[0].width, screens[0].height, screens[0].refresh_hz),
            (1512, 982, Some(120.0))
        );
        let disks = parse_storage(
            r#"{"SPNVMeDataType":[{"_items":[{"device_model":"APPLE SSD AP0512Z","size_in_bytes":500277790720,"device_serial":"SSD-SERIAL-3"}]}]}"#,
        );
        assert_eq!(disks[0].size_bytes, Some(500_277_790_720));
        assert!(!format!("{disks:?}{gpus:?}{screens:?}{model}").contains("SERIAL"));
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn crash_reports_become_events_by_file_name_without_the_host_name() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in [
            "Safari_2026-12-11-190504_alices-macbook.ips",
            "Editor_2026-12-11-191000_alices-macbook.hang",
            "Kernel_2026-12-10-030000_alices-macbook.panic",
            "notes.txt",
            "Retired_2026-12-11-190504_alices-macbook.diag",
            "My-App-2026-12-12-101112.ips",
            "JetsamEvent-2026-12-12-101500.ips",
            "Busy.cpu_resource-2026-12-12-101600.ips",
        ] {
            fs::write(dir.path().join(file), "contents that are never read").expect("write");
        }
        let since = OffsetDateTime::now_utc() - time::Duration::days(1);
        let read = events_from(&[dir.path().to_owned()], since, 10);
        let mut classes: Vec<_> = read
            .events
            .iter()
            .map(|e| (e.id.clone(), e.class))
            .collect();
        classes.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            classes,
            [
                (
                    "macos/Editor/2026-12-11-191000".to_owned(),
                    EventClass::AppHang
                ),
                (
                    "macos/JetsamEvent/2026-12-12-101500".to_owned(),
                    EventClass::OutOfMemory
                ),
                (
                    "macos/Kernel/2026-12-10-030000".to_owned(),
                    EventClass::SystemCrash
                ),
                (
                    "macos/My-App/2026-12-12-101112".to_owned(),
                    EventClass::AppCrash
                ),
                (
                    "macos/Safari/2026-12-11-190504".to_owned(),
                    EventClass::AppCrash
                ),
            ]
        );
        assert!(!format!("{read:?}").contains("alice"));
        assert!(
            events_from(&[dir.path().join("missing")], since, 10)
                .events
                .is_empty()
        );
    }
}
