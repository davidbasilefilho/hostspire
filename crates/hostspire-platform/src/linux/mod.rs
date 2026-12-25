//! Linux sources: `hwmon` sensors, the AMD GPU driver's files, the counters and the pressure files of
//! `/proc`, the memory, the details of each process, the window in front as the compositor tells it, the
//! battery, the journal and the package databases. Every function that reads files takes the
//! root directory, so tests read a fixture tree instead of the machine.

mod counters;
mod foreground;
mod memory;
mod pressure;
pub(crate) mod processes;
pub(crate) mod service;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use time::OffsetDateTime;

use crate::command;
use crate::events::{EventClass, EventRead, Level, RawEvent};
use crate::inventory::{
    DiskInfo, DisplayInfo, InventoryPart, InventoryReport, SoftwareInfo, tidy_software,
};
use crate::nvidia::NvidiaSource;
use crate::session::{SessionError, Stop};
use crate::source::{Context, ForegroundSource, GpuLabels, Missing, Source};
use crate::types::{Diagnostic, Observation, Quantity, SourceStatus};

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn read_number(path: &Path) -> Option<f64> {
    read_trimmed(path)?.parse().ok()
}

/// The PCI bus of a device directory, from the `PCI_SLOT_NAME=0000:0a:00.0` line of `uevent`.
pub(crate) fn pci_bus(device: &Path) -> Option<u32> {
    let uevent = fs::read_to_string(device.join("uevent")).ok()?;
    let slot = uevent
        .lines()
        .find_map(|line| line.strip_prefix("PCI_SLOT_NAME="))?;
    u32::from_str_radix(slot.split(':').nth(1)?, 16).ok()
}

/// One reading of the `hwmon` tree before it is given a label.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HwmonReading {
    pub quantity: Quantity,
    pub label: Option<String>,
    pub gpu_bus: Option<u32>,
    pub value: f64,
}

/// How well a sensor stands for the processor's temperature, higher being better, or `None` when
/// it is not the processor's. `Tdie` is the die itself, `Tctl` is the control value AMD adds an
/// offset to on some models, and Intel gives the package.
fn cpu_temperature_rank(name: &str, label: Option<&str>) -> Option<u8> {
    match (name, label) {
        ("k10temp" | "zenpower", Some("Tdie")) => Some(3),
        ("k10temp" | "zenpower", Some("Tctl")) => Some(2),
        ("coretemp", Some("Package id 0")) => Some(1),
        _ => None,
    }
}

/// Reads every sensor under `<root>/sys/class/hwmon`. A sensor that cannot be read or has an
/// implausible value is skipped. The processor has one temperature and one power in the result,
/// from the best sensor for it, because a machine can list several (`Tdie` and `Tctl` of one
/// chip, or an Intel and an AMD driver on one board) and two readings under one name would be
/// two values at one instant.
pub(crate) fn read_hwmon(root: &Path) -> Vec<HwmonReading> {
    let mut readings = Vec::new();
    let mut cpu_temperature: Option<(u8, f64)> = None;
    let mut cpu_power: Option<f64> = None;
    let Ok(entries) = fs::read_dir(root.join("sys/class/hwmon")) else {
        return readings;
    };
    let mut directories: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    directories.sort();
    for directory in directories {
        let Some(name) = read_trimmed(&directory.join("name")) else {
            continue;
        };
        let gpu_bus = (name == "amdgpu")
            .then(|| pci_bus(&directory.join("device")))
            .flatten();
        for index in 1..=16 {
            let label = read_trimmed(&directory.join(format!("temp{index}_label")));
            let Some(celsius) = read_number(&directory.join(format!("temp{index}_input")))
                .map(|milli| milli / 1000.0)
                .filter(|celsius| (-40.0..=150.0).contains(celsius))
            else {
                continue;
            };
            if let Some(rank) = cpu_temperature_rank(&name, label.as_deref()) {
                if cpu_temperature.is_none_or(|(best, _)| rank > best) {
                    cpu_temperature = Some((rank, celsius));
                }
                continue;
            }
            let (quantity, label) = match (name.as_str(), label.as_deref()) {
                ("amdgpu", Some("edge")) => (Quantity::GpuTemp, None),
                ("amdgpu", Some("junction")) => (Quantity::GpuHotspotTemp, None),
                ("amdgpu", Some("mem")) => (Quantity::GpuMemTemp, None),
                _ => (
                    Quantity::SensorTemp,
                    Some(format!(
                        "{name}/{}",
                        label.unwrap_or_else(|| format!("temp{index}"))
                    )),
                ),
            };
            readings.push(HwmonReading {
                quantity,
                label,
                gpu_bus,
                value: celsius,
            });
        }
        for index in 1..=8 {
            if let Some(rpm) = read_number(&directory.join(format!("fan{index}_input")))
                .filter(|rpm| (0.0..=30_000.0).contains(rpm))
            {
                let (quantity, label) = if name == "amdgpu" {
                    (Quantity::GpuFan, None)
                } else {
                    (Quantity::SensorFan, Some(format!("{name}/fan{index}")))
                };
                readings.push(HwmonReading {
                    quantity,
                    label,
                    gpu_bus,
                    value: rpm,
                });
            }
        }
        let power = ["power1_average", "power1_input"]
            .iter()
            .find_map(|file| read_number(&directory.join(file)))
            .map(|micro| micro / 1_000_000.0)
            .filter(|watts| (0.0..=2_000.0).contains(watts));
        if let Some(watts) = power {
            match name.as_str() {
                "amdgpu" => readings.push(HwmonReading {
                    quantity: Quantity::GpuPower,
                    label: None,
                    gpu_bus,
                    value: watts,
                }),
                "k10temp" | "zenpower" | "coretemp" => {
                    cpu_power.get_or_insert(watts);
                }
                _ => {}
            }
        }
        if name == "amdgpu" {
            let limit = read_number(&directory.join("power1_cap"))
                .map(|micro| micro / 1_000_000.0)
                .filter(|watts| *watts > 0.0 && *watts <= 2_000.0);
            // The first voltage is that of the graphics core; an integrated card lists a second one,
            // of the rest of the chip.
            let voltage = (read_trimmed(&directory.join("in0_label")).as_deref() == Some("vddgfx"))
                .then(|| read_number(&directory.join("in0_input")))
                .flatten()
                .map(|milli| milli / 1000.0)
                .filter(|volts| (0.0..=3.0).contains(volts));
            for (quantity, value) in [
                (Quantity::GpuPowerLimit, limit),
                (Quantity::GpuVoltage, voltage),
            ] {
                readings.extend(value.map(|value| HwmonReading {
                    quantity,
                    label: None,
                    gpu_bus,
                    value,
                }));
            }
            for (index, quantity) in [(1, Quantity::GpuClock), (2, Quantity::GpuMemClock)] {
                if let Some(mhz) = read_number(&directory.join(format!("freq{index}_input")))
                    .map(|hz| hz / 1_000_000.0)
                    .filter(|mhz| (0.0..=10_000.0).contains(mhz))
                {
                    readings.push(HwmonReading {
                        quantity,
                        label: None,
                        gpu_bus,
                        value: mhz,
                    });
                }
            }
        }
    }
    for (quantity, value) in [
        (
            Quantity::CpuTemp,
            cpu_temperature.map(|(_, celsius)| celsius),
        ),
        (Quantity::CpuPower, cpu_power),
    ] {
        if let Some(value) = value {
            readings.push(HwmonReading {
                quantity,
                label: None,
                gpu_bus: None,
                value,
            });
        }
    }
    readings
}

/// The `hwmon` sensors, with GPU readings labelled like the other GPU sources.
struct Hwmon {
    root: PathBuf,
}

impl Hwmon {
    fn new(root: PathBuf) -> Hwmon {
        Hwmon { root }
    }
}

/// What the sensors can give. Which of them a machine has differs, and only those are said to work.
const HWMON: &[Quantity] = &[
    Quantity::CpuTemp,
    Quantity::GpuTemp,
    Quantity::GpuHotspotTemp,
    Quantity::GpuMemTemp,
    Quantity::GpuPower,
    Quantity::GpuPowerLimit,
    Quantity::GpuVoltage,
    Quantity::GpuClock,
    Quantity::GpuMemClock,
    Quantity::GpuFan,
    Quantity::SensorTemp,
    Quantity::SensorFan,
];

pub(crate) fn label_gpu(labels: &mut GpuLabels, bus: Option<u32>) -> String {
    labels.label(bus.unwrap_or(u32::MAX))
}

impl Source for Hwmon {
    fn read(&mut self, context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let readings = read_hwmon(&self.root);
        if readings.is_empty() {
            return SourceStatus::unavailable(
                "linux.hwmon",
                HWMON,
                "the kernel exposes no readable hardware monitoring sensor",
            );
        }
        let mut found: Vec<Quantity> = Vec::new();
        for reading in readings {
            if !found.contains(&reading.quantity) {
                found.push(reading.quantity);
            }
            let label = match reading.quantity {
                Quantity::GpuTemp
                | Quantity::GpuHotspotTemp
                | Quantity::GpuMemTemp
                | Quantity::GpuPower
                | Quantity::GpuPowerLimit
                | Quantity::GpuVoltage
                | Quantity::GpuClock
                | Quantity::GpuMemClock
                | Quantity::GpuFan => Some(label_gpu(&mut context.gpus, reading.gpu_bus)),
                _ => reading.label,
            };
            out.extend(Observation::new(reading.quantity, label, reading.value));
        }
        SourceStatus::working("linux.hwmon", &found)
    }
}

/// Battery charge and power from `/sys/class/power_supply`.
struct Battery {
    root: PathBuf,
}

impl Battery {
    fn new(root: PathBuf) -> Battery {
        Battery { root }
    }
}

const BATTERY: &[Quantity] = &[Quantity::BatteryCharge, Quantity::BatteryPower];

/// Reads the first battery of the machine under `<root>/sys/class/power_supply`: its charge in
/// percent and its power in watts, positive while charging. A battery whose `scope` is `Device`
/// belongs to something plugged in or paired with the machine (a mouse, a headset, a phone), not
/// to the machine; one without a `scope` is the machine's.
pub(crate) fn read_battery(root: &Path) -> Option<(f64, Option<f64>)> {
    let mut supplies: Vec<PathBuf> = fs::read_dir(root.join("sys/class/power_supply"))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    supplies.sort();
    let battery = supplies.into_iter().find(|path| {
        read_trimmed(&path.join("type")).as_deref() == Some("Battery")
            && read_trimmed(&path.join("scope")).is_none_or(|scope| scope == "System")
    })?;
    let charge = read_number(&battery.join("capacity")).filter(|c| (0.0..=100.0).contains(c))?;
    let watts = read_number(&battery.join("power_now"))
        .map(|micro| micro / 1_000_000.0)
        .or_else(|| {
            let amps = read_number(&battery.join("current_now"))? / 1_000_000.0;
            let volts = read_number(&battery.join("voltage_now"))? / 1_000_000.0;
            Some(amps * volts)
        });
    let watts = watts.filter(|watts| watts.abs() <= 500.0).map(|watts| {
        match read_trimmed(&battery.join("status")).as_deref() {
            Some("Discharging") => -watts.abs(),
            Some("Charging") => watts.abs(),
            _ => watts,
        }
    });
    Some((charge, watts))
}

impl Source for Battery {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        match read_battery(&self.root) {
            Some((charge, watts)) => {
                out.extend(Observation::new(Quantity::BatteryCharge, None, charge));
                out.extend(
                    watts.and_then(|watts| Observation::new(Quantity::BatteryPower, None, watts)),
                );
                SourceStatus::working("linux.battery", BATTERY)
            }
            None => {
                SourceStatus::unavailable("linux.battery", BATTERY, "this machine has no battery")
            }
        }
    }
}

pub(crate) fn sources() -> Vec<Box<dyn Source>> {
    let root = PathBuf::from("/");
    vec![
        Box::new(Hwmon::new(root.clone())),
        Box::new(NvidiaSource::new()),
        Box::new(counters::PackagePower::new(root.clone())),
        Box::new(counters::SharedMemory::new(root.clone())),
        Box::new(counters::GpuMemoryUse::new(root.clone())),
        Box::new(counters::Disks::new(root.clone())),
        Box::new(pressure::Pressure::new(root.clone())),
        Box::new(memory::Paging::new(root.clone())),
        Box::new(memory::CompressedSwap::new(root.clone())),
        Box::new(memory::FilesInMemory::new(root.clone())),
        Box::new(counters::Interrupts::new(root.clone())),
        Box::new(Battery::new(root)),
        Box::new(Missing::new(
            "linux.cpu-limit",
            &[Quantity::CpuLimit],
            "Linux has no counter of how far power or heat holds the processor back: the maximum frequency of cpufreq is a setting that thermal limits do not change on most drivers",
        )),
        Box::new(Missing::new(
            "linux.page-reads",
            &[Quantity::PageReads],
            "Linux counts the faults that waited for a disk (mem.faults.hard) and not the reads that answered them",
        )),
        Box::new(Missing::new(
            "linux.cpu-voltage",
            &[Quantity::CpuVoltage],
            "Linux exposes no CPU core voltage to a program without a vendor driver",
        )),
        Box::new(Missing::new(
            "linux.frames",
            &[Quantity::Fps],
            "Linux tells an ordinary program nothing about the frames that another program shows",
        )),
    ]
}

pub(crate) fn foreground() -> Box<dyn ForegroundSource> {
    let variable = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    Box::new(foreground::Hyprland::new(
        variable("XDG_RUNTIME_DIR").map(PathBuf::from),
        variable("HYPRLAND_INSTANCE_SIGNATURE").and_then(|name| name.into_string().ok()),
    ))
}

/// The folder that the developer tools are run from: a system folder, where no project file
/// chooses a version.
pub(crate) fn probe_directory() -> Option<PathBuf> {
    Some(PathBuf::from("/usr"))
}

/// Linux ends a process with a signal, which the caller handles already: there is nothing to
/// wait for.
pub(crate) fn wait_for_session_end(_reason: &str, _stop: Stop) -> Result<(), SessionError> {
    Err(SessionError::NotNeeded)
}

/// Fills the parts of the inventory that Linux answers through files and commands.
pub(crate) fn inventory(report: &mut InventoryReport) {
    inventory_from(report, Path::new("/"));
    software(report);
    // The driver of the other cards is part of the kernel, whose version the inventory has, and of
    // Mesa, which draws and is what an update changes.
    let mesa = mesa_version(&report.inventory.software);
    for gpu in &mut report.inventory.gpus {
        if gpu.driver_version.is_none() && !is_nvidia(&gpu.name) {
            gpu.driver_version.clone_from(&mesa);
        }
    }
}

/// The packages that hold the drivers of Mesa: Arch, then Debian, then Fedora and openSUSE.
const MESA_PACKAGES: [&str; 5] = [
    "mesa",
    "mesa-git",
    "mesa-vulkan-drivers",
    "libgl1-mesa-dri",
    "mesa-dri-drivers",
];

/// The version of Mesa as a graphics driver, such as `Mesa 27.0.1-1`.
pub(crate) fn mesa_version(software: &[SoftwareInfo]) -> Option<String> {
    MESA_PACKAGES.iter().find_map(|package| {
        // A system with two architectures lists the package as `name:architecture`.
        let entry = software
            .iter()
            .find(|entry| entry.name.split(':').next() == Some(*package))?;
        entry
            .version
            .as_ref()
            .map(|version| format!("Mesa {version}"))
    })
}

pub(crate) fn inventory_from(report: &mut InventoryReport, root: &Path) {
    let dmi = root.join("sys/class/dmi/id");
    let board = &mut report.inventory.board;
    board.bios_version = read_trimmed(&dmi.join("bios_version"));
    board.bios_date = read_trimmed(&dmi.join("bios_date"));
    if board.vendor.is_none() {
        board.vendor = read_trimmed(&dmi.join("board_vendor"));
    }
    if board.model.is_none() {
        board.model = read_trimmed(&dmi.join("board_name"));
    }
    report.note_unreadable(
        InventoryPart::Memory,
        "memory",
        "memory module details come from the firmware table, which Linux lets only root read",
    );
    report.inventory.disks = disks(root);
    if report.inventory.disks.is_empty() {
        // A folder that cannot be read says nothing about the disks; one that is read and lists
        // none is an answer.
        if fs::read_dir(root.join("sys/block")).is_err() {
            report.note_unreadable(
                InventoryPart::Disks,
                "disks",
                "the disks could not be listed: /sys/block is not readable",
            );
        } else {
            report.note("disks", "no physical disk is listed under /sys/block");
        }
    }
    report.inventory.displays = displays(root);
    if report.inventory.displays.is_empty() {
        if fs::read_dir(root.join("sys/class/drm")).is_err() {
            report.note_unreadable(
                InventoryPart::Displays,
                "displays",
                "the displays could not be listed: /sys/class/drm is not readable",
            );
        } else {
            report.note(
                "displays",
                "no connected display is listed under /sys/class/drm",
            );
        }
    }
    report.inventory.security.secure_boot = secure_boot(root);
    if report.inventory.security.secure_boot.is_none() {
        report.note(
            "security",
            "Secure Boot state is not exposed (legacy boot or restricted)",
        );
    }
    report.note("security", "memory integrity is a Windows feature");
    // The version file belongs to the NVIDIA driver, so it describes the NVIDIA cards only: an
    // integrated or AMD card does not run it.
    let driver = nvidia_driver_version(root);
    for gpu in report
        .inventory
        .gpus
        .iter_mut()
        .filter(|gpu| is_nvidia(&gpu.name))
    {
        gpu.driver_version.clone_from(&driver);
    }
}

/// Whether the name a GPU is listed under is an NVIDIA card's.
pub(crate) fn is_nvidia(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("nvidia") || lower.contains("geforce")
}

/// `SecureBoot-<guid>` holds four attribute bytes and then the value.
pub(crate) fn secure_boot(root: &Path) -> Option<bool> {
    let directory = root.join("sys/firmware/efi/efivars");
    let entry = fs::read_dir(directory).ok()?.flatten().find(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with("SecureBoot-")
    })?;
    let bytes = fs::read(entry.path()).ok()?;
    bytes.get(4).map(|value| *value == 1)
}

fn nvidia_driver_version(root: &Path) -> Option<String> {
    let text = fs::read_to_string(root.join("proc/driver/nvidia/version")).ok()?;
    parse_nvidia_version(&text)
}

/// `NVRM version: NVIDIA UNIX x86_64 Kernel Module  550.54.14  Sun Mar ...`
pub(crate) fn parse_nvidia_version(text: &str) -> Option<String> {
    text.lines()
        .find(|line| line.starts_with("NVRM version"))?
        .split_whitespace()
        .find(|word| word.contains('.') && word.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .map(str::to_owned)
}

pub(crate) fn disks(root: &Path) -> Vec<DiskInfo> {
    let Ok(entries) = fs::read_dir(root.join("sys/block")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            !["loop", "ram", "zram", "dm-", "md", "sr", "fd"]
                .iter()
                .any(|skip| name.starts_with(skip))
        })
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let base = root.join("sys/block").join(&name);
            let rotational = read_trimmed(&base.join("queue/rotational")).as_deref() == Some("1");
            DiskInfo {
                model: read_trimmed(&base.join("device/model")),
                kind: Some(
                    if name.starts_with("nvme") {
                        "NVMe"
                    } else if rotational {
                        "HDD"
                    } else {
                        "SSD"
                    }
                    .to_owned(),
                ),
                // `size` counts 512-byte sectors regardless of the device's block size.
                size_bytes: read_number(&base.join("size")).map(|sectors| (sectors * 512.0) as u64),
            }
        })
        .collect()
}

/// Connected outputs and the first (preferred) mode of each. The kernel lists no refresh rate.
pub(crate) fn displays(root: &Path) -> Vec<DisplayInfo> {
    let Ok(entries) = fs::read_dir(root.join("sys/class/drm")) else {
        return Vec::new();
    };
    let mut outputs: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    outputs.sort();
    outputs
        .into_iter()
        .filter(|path| read_trimmed(&path.join("status")).as_deref() == Some("connected"))
        .filter_map(|path| {
            let mode = read_trimmed(&path.join("modes"))
                .and_then(|modes| modes.lines().next().map(str::to_owned))?;
            let (width, height) = mode.split_once('x')?;
            Some(DisplayInfo {
                name: None,
                width: width.parse().ok()?,
                height: height
                    .trim_end_matches(|c: char| !c.is_ascii_digit())
                    .parse()
                    .ok()?,
                refresh_hz: None,
            })
        })
        .collect()
}

const PACKAGE_TIMEOUT: Duration = Duration::from_secs(60);

/// A package manager: its program, its arguments and the parser of what it prints.
type PackageManager = (
    &'static str,
    &'static [&'static str],
    fn(&str) -> Vec<SoftwareInfo>,
);

fn software(report: &mut InventoryReport) {
    let managers: [PackageManager; 3] = [
        (
            "/usr/bin/dpkg-query",
            &["-W", "-f=${Package}\t${Version}\n"],
            parse_tab_separated,
        ),
        (
            "/usr/bin/rpm",
            &["-qa", "--qf", "%{NAME}\t%{VERSION}-%{RELEASE}\n"],
            parse_tab_separated,
        ),
        ("/usr/bin/pacman", &["-Q"], parse_space_separated),
    ];
    for (program, arguments, parse) in managers {
        let program = Path::new(program);
        if !program.is_file() {
            continue;
        }
        match command::run(program, arguments, PACKAGE_TIMEOUT) {
            Ok(output) if output.success => {
                report.inventory.software = tidy_software(parse(&output.stdout));
                return;
            }
            Ok(_) | Err(_) => report.note("software", "the package manager did not answer"),
        }
    }
    // Reaching here, no manager gave a list.
    report.note_unreadable(
        InventoryPart::Software,
        "software",
        "no supported package manager (dpkg, rpm, pacman) answered",
    );
}

pub(crate) fn parse_tab_separated(text: &str) -> Vec<SoftwareInfo> {
    text.lines()
        .filter_map(|line| {
            let (name, version) = line.split_once('\t')?;
            Some(SoftwareInfo {
                name: name.trim().to_owned(),
                version: Some(version.trim().to_owned()).filter(|v| !v.is_empty()),
            })
        })
        .collect()
}

pub(crate) fn parse_space_separated(text: &str) -> Vec<SoftwareInfo> {
    text.lines()
        .filter_map(|line| {
            let (name, version) = line.split_once(' ')?;
            Some(SoftwareInfo {
                name: name.trim().to_owned(),
                version: Some(version.trim().to_owned()).filter(|v| !v.is_empty()),
            })
        })
        .collect()
}

const JOURNAL_TIMEOUT: Duration = Duration::from_secs(30);
/// `MESSAGE_ID` of systemd-coredump's "Process dumped core" entries.
const COREDUMP_MESSAGE_ID: &str = "fc2e22bc6ee647b6b90729ab34a250b1";

/// The arguments of the two journal queries: the kernel's warnings and worse, and the core dumps.
///
/// Both cover every boot, not only the current one as `-k` would, because the entries that
/// explain a crash are in the boot that ended with it. Neither asks for a number of lines:
/// `journalctl` counts those from the end, so a limit would keep the newest and drop the oldest,
/// and the events are read oldest first with the rest left for the next read.
pub(crate) fn journal_arguments(since: OffsetDateTime) -> [Vec<String>; 2] {
    let common = |query: &[&str]| {
        let mut arguments: Vec<String> = [
            "--output=json",
            "--output-fields=MESSAGE,MESSAGE_ID,COREDUMP_COMM,COREDUMP_EXE,COREDUMP_SIGNAL_NAME",
            "--no-pager",
        ]
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect();
        arguments.push(format!("--since=@{}", since.unix_timestamp()));
        arguments.extend(query.iter().map(|argument| (*argument).to_owned()));
        arguments
    };
    [
        common(&["--priority=warning", "_TRANSPORT=kernel"]),
        common(&[&format!("MESSAGE_ID={COREDUMP_MESSAGE_ID}")]),
    ]
}

pub(crate) fn events(since: OffsetDateTime, limit: usize) -> EventRead {
    let mut read = EventRead::default();
    let program = Path::new("/usr/bin/journalctl");
    if !program.is_file() {
        read.diagnostics.push(Diagnostic {
            source: "events",
            reason: "journalctl is not installed, so the journal cannot be read".to_owned(),
        });
        return read;
    }
    for arguments in journal_arguments(since) {
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        match command::run(program, &arguments, JOURNAL_TIMEOUT) {
            Ok(output) if output.success || output.cut => {
                read.events.extend(parse_journal(&output.stdout, since));
                if output.cut
                    && let Some(last) = last_journal_time(&output.stdout)
                {
                    read.cut_at(last);
                }
                if output.stderr.contains("not seeing messages") {
                    read.diagnostics.push(Diagnostic {
                        source: "events",
                        reason: "only your own journal entries are readable; membership of the \
                                 systemd-journal group shows those of the system"
                            .to_owned(),
                    });
                }
            }
            Ok(output) => read.diagnostics.push(Diagnostic {
                source: "events",
                reason: format!(
                    "the journal could not be read: {}",
                    output
                        .stderr
                        .lines()
                        .next()
                        .unwrap_or("permission denied")
                        .trim()
                ),
            }),
            Err(reason) => read.diagnostics.push(Diagnostic {
                source: "events",
                reason,
            }),
        }
    }
    read.diagnostics.dedup();
    read.keep_oldest(limit);
    read
}

/// When the last entry of `journalctl -o json` output was written. A line that was cut short is no
/// entry.
pub(crate) fn last_journal_time(text: &str) -> Option<OffsetDateTime> {
    text.lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|entry| journal_time(&entry))
}

fn journal_time(entry: &serde_json::Value) -> Option<OffsetDateTime> {
    let micros: i128 = field(entry, "__REALTIME_TIMESTAMP")?.parse().ok()?;
    OffsetDateTime::from_unix_timestamp_nanos(micros.checked_mul(1000)?).ok()
}

/// Parses `journalctl -o json` lines and keeps the entries that matter.
pub(crate) fn parse_journal(text: &str, since: OffsetDateTime) -> Vec<RawEvent> {
    text.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|entry| classify_journal(&entry))
        .filter(|event| event.at >= since)
        .collect()
}

fn field<'a>(entry: &'a serde_json::Value, name: &str) -> Option<&'a str> {
    entry.get(name)?.as_str()
}

/// The longest process name the kernel keeps (`comm`), in bytes.
const COMM_LENGTH: usize = 15;

/// The name of the program a core dump belongs to. The kernel cuts `comm` at fifteen bytes, so a
/// long name is read from the executable's file name, which has all of it; a `comm` that is not
/// a cut (a Windows program under Wine has the loader as its executable and its own name as `comm`)
/// is the name.
fn dumped_program(comm: Option<&str>, executable_name: Option<&str>) -> Option<String> {
    match (comm, executable_name) {
        (Some(comm), Some(name)) if comm.len() >= COMM_LENGTH && name.starts_with(comm) => {
            Some(name.to_owned())
        }
        (Some(comm), _) => Some(comm.to_owned()),
        (None, Some(name)) => Some(name.to_owned()),
        (None, None) => None,
    }
}

/// A journal entry as a stable id: the journal's own cursor, which holds the boot, the
/// monotonic time and the realtime of the entry.
fn classify_journal(entry: &serde_json::Value) -> Option<RawEvent> {
    let cursor = field(entry, "__CURSOR")?.to_owned();
    let at = journal_time(entry)?;
    let message = field(entry, "MESSAGE").unwrap_or_default();

    if field(entry, "MESSAGE_ID") == Some(COREDUMP_MESSAGE_ID) {
        let executable = dumped_program(
            field(entry, "COREDUMP_COMM"),
            field(entry, "COREDUMP_EXE").map(|path| path.rsplit('/').next().unwrap_or(path)),
        );
        let signal = field(entry, "COREDUMP_SIGNAL_NAME").unwrap_or("a signal");
        return Some(RawEvent {
            id: cursor,
            at,
            class: EventClass::AppCrash,
            level: Level::Error,
            source: "journal/systemd-coredump".to_owned(),
            detail: format!(
                "{} dumped core on {signal}",
                executable.as_deref().unwrap_or("A process")
            ),
            executable,
        });
    }

    let lower = message.to_ascii_lowercase();
    let (class, level) = if lower.contains("out of memory: kill") || lower.contains("oom-kill:") {
        (EventClass::OutOfMemory, Level::Error)
    } else if lower.contains("machine check")
        || lower.contains("mce:")
        || lower.contains("edac ") && lower.contains("error")
        || lower.contains("hardware error")
    {
        (EventClass::HardwareError, Level::Error)
    } else if lower.contains("gpu reset")
        || lower.contains("gpu hang")
        || lower.contains("nvrm: xid")
        || lower.contains("ring gfx") && lower.contains("timeout")
    {
        (EventClass::GpuReset, Level::Warning)
    } else if lower.contains("i/o error")
        || lower.contains("buffer i/o")
        || lower.contains("failed command") && lower.contains("ata")
        || lower.contains("critical medium error")
    {
        (EventClass::DiskError, Level::Error)
    } else if lower.starts_with("oops")
        || lower.contains("kernel bug at")
        || lower.contains("unable to handle kernel")
        || lower.contains("kernel panic")
    {
        (EventClass::SystemCrash, Level::Critical)
    } else {
        return None;
    };
    let executable = (class == EventClass::OutOfMemory)
        .then(|| oom_victim(message))
        .flatten();
    Some(RawEvent {
        id: cursor,
        at,
        class,
        level,
        source: "journal/kernel".to_owned(),
        detail: message.to_owned(),
        executable,
    })
}

/// The process name in `Out of memory: Killed process 4242 (game) total-vm:...`.
pub(crate) fn oom_victim(message: &str) -> Option<String> {
    let after = message.split("Killed process").nth(1)?;
    let open = after.find('(')?;
    let close = after[open..].find(')')? + open;
    Some(after[open + 1..close].to_owned()).filter(|name| !name.is_empty())
}

/// Number of file descriptors this process holds open.
pub(crate) fn open_handle_count() -> Option<usize> {
    fs::read_dir("/proc/self/fd")
        .ok()
        .map(|entries| entries.count())
}

/// Linux executables carry no product name.
pub(crate) fn executable_info(_path: &Path) -> crate::executable::ExecutableInfo {
    crate::executable::ExecutableInfo::default()
}

/// Steam under the home folder, and the games of Epic that Heroic or Legendary installed: Epic has no
/// launcher here.
pub(crate) fn game_roots() -> crate::games::GameRoots {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute());
    crate::games::GameRoots {
        steam: home
            .as_deref()
            .and_then(|home| crate::games::first_steam(crate::games::steam_candidates_under(home))),
        epic_manifests: None,
        legendary: home
            .as_deref()
            .map(crate::games::legendary_lists_under)
            .unwrap_or_default(),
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

    fn read_all(source: &mut dyn Source) -> (Vec<Observation>, SourceStatus) {
        let mut context = Context::default();
        let mut out = Vec::new();
        let status = source.read(&mut context, &mut out);
        (out, status)
    }

    fn find(out: &[Observation], quantity: Quantity, label: Option<&str>) -> Option<f64> {
        out.iter()
            .find(|o| o.quantity == quantity && o.label.as_deref() == label)
            .map(|o| o.value)
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn hwmon_maps_cpu_and_gpu_sensors_to_their_quantities_and_labels_the_gpu_by_bus() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(root, "sys/class/hwmon/hwmon0/name", "amdgpu\n");
        write(
            root,
            "sys/class/hwmon/hwmon0/device/uevent",
            "DRIVER=amdgpu\nPCI_SLOT_NAME=0000:0a:00.0\n",
        );
        write(root, "sys/class/hwmon/hwmon0/temp1_input", "39000\n");
        write(root, "sys/class/hwmon/hwmon0/temp1_label", "edge\n");
        write(root, "sys/class/hwmon/hwmon0/temp2_input", "42000\n");
        write(root, "sys/class/hwmon/hwmon0/temp2_label", "junction\n");
        write(root, "sys/class/hwmon/hwmon0/power1_average", "25000000\n");
        write(root, "sys/class/hwmon/hwmon0/power1_cap", "170000000\n");
        write(root, "sys/class/hwmon/hwmon0/in0_label", "vddgfx\n");
        write(root, "sys/class/hwmon/hwmon0/in0_input", "536\n");
        write(root, "sys/class/hwmon/hwmon0/freq1_input", "178000000\n");
        write(root, "sys/class/hwmon/hwmon0/fan1_input", "0\n");
        write(root, "sys/class/hwmon/hwmon1/name", "k10temp\n");
        write(root, "sys/class/hwmon/hwmon1/temp1_input", "61250\n");
        write(root, "sys/class/hwmon/hwmon1/temp1_label", "Tctl\n");
        write(root, "sys/class/hwmon/hwmon2/name", "nvme\n");
        write(root, "sys/class/hwmon/hwmon2/temp1_input", "-300000\n"); // garbled
        write(root, "sys/class/hwmon/hwmon2/temp2_input", "35000\n");
        let (out, status) = read_all(&mut Hwmon::new(root.to_owned()));
        assert_eq!(status.state, crate::types::SourceState::Working);
        assert_eq!(find(&out, Quantity::GpuTemp, Some("gpu0")), Some(39.0));
        assert_eq!(
            find(&out, Quantity::GpuHotspotTemp, Some("gpu0")),
            Some(42.0)
        );
        assert_eq!(find(&out, Quantity::GpuPower, Some("gpu0")), Some(25.0));
        assert_eq!(
            find(&out, Quantity::GpuPowerLimit, Some("gpu0")),
            Some(170.0)
        );
        assert_eq!(find(&out, Quantity::GpuVoltage, Some("gpu0")), Some(0.536));
        assert_eq!(find(&out, Quantity::GpuClock, Some("gpu0")), Some(178.0));
        assert_eq!(find(&out, Quantity::GpuFan, Some("gpu0")), Some(0.0));
        assert_eq!(find(&out, Quantity::CpuTemp, None), Some(61.25));
        assert_eq!(
            find(&out, Quantity::SensorTemp, Some("nvme/temp2")),
            Some(35.0)
        );
        // No sensor here gives the power of the processor, and the source does not claim it does.
        assert!(status.provides.contains(&Quantity::CpuTemp));
        assert!(!status.provides.contains(&Quantity::CpuPower));
        assert_eq!(
            out.iter()
                .filter(|o| o.quantity == Quantity::SensorTemp)
                .count(),
            1
        );
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_machine_without_sensors_or_battery_says_so_instead_of_reporting_zero() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (out, status) = read_all(&mut Hwmon::new(dir.path().to_owned()));
        assert!(
            out.is_empty() && matches!(status.state, crate::types::SourceState::Unavailable { .. })
        );
        let (out, status) = read_all(&mut Battery::new(dir.path().to_owned()));
        assert!(
            out.is_empty() && matches!(status.state, crate::types::SourceState::Unavailable { .. })
        );
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn battery_power_is_negative_while_discharging() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(root, "sys/class/power_supply/AC/type", "Mains\n");
        write(root, "sys/class/power_supply/BAT0/type", "Battery\n");
        write(root, "sys/class/power_supply/BAT0/capacity", "87\n");
        write(root, "sys/class/power_supply/BAT0/status", "Discharging\n");
        write(root, "sys/class/power_supply/BAT0/current_now", "1500000\n");
        write(
            root,
            "sys/class/power_supply/BAT0/voltage_now",
            "12000000\n",
        );
        let (out, _) = read_all(&mut Battery::new(root.to_owned()));
        assert_eq!(find(&out, Quantity::BatteryCharge, None), Some(87.0));
        assert_eq!(find(&out, Quantity::BatteryPower, None), Some(-18.0));
    }

    // Mistake caught: the driver of a session unknown on a Debian with two architectures, or the
    // version of a package whose name merely begins with that of Mesa.
    #[test]
    fn the_version_of_mesa_is_found_under_the_name_each_distribution_gives_it() {
        let package = |name: &str, version: &str| SoftwareInfo {
            name: name.to_owned(),
            version: Some(version.to_owned()),
        };
        let debian = [
            package("mesa-common-dev", "1"),
            package("mesa-vulkan-drivers:amd64", "27.0.1"),
        ];
        assert_eq!(mesa_version(&debian).as_deref(), Some("Mesa 27.0.1"));
        assert_eq!(mesa_version(&debian[..1]), None);
    }

    // Mistake caught: the battery of a wireless mouse or headset, which the kernel lists next to
    // the machine's own, taken for the machine's charge.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_battery_of_a_device_is_not_the_machines() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        // The device's folder sorts before the machine's, so it is the one found first without
        // the scope.
        write(root, "sys/class/power_supply/BAT0/type", "Battery\n");
        write(root, "sys/class/power_supply/BAT0/scope", "System\n");
        write(root, "sys/class/power_supply/BAT0/capacity", "87\n");
        write(root, "sys/class/power_supply/AAA-mouse/type", "Battery\n");
        write(root, "sys/class/power_supply/AAA-mouse/scope", "Device\n");
        write(root, "sys/class/power_supply/AAA-mouse/capacity", "12\n");
        assert_eq!(read_battery(root).map(|(charge, _)| charge), Some(87.0));

        let only_a_mouse = tempfile::tempdir().expect("temp dir");
        write(
            only_a_mouse.path(),
            "sys/class/power_supply/AAA-mouse/type",
            "Battery\n",
        );
        write(
            only_a_mouse.path(),
            "sys/class/power_supply/AAA-mouse/scope",
            "Device\n",
        );
        write(
            only_a_mouse.path(),
            "sys/class/power_supply/AAA-mouse/capacity",
            "12\n",
        );
        assert_eq!(read_battery(only_a_mouse.path()), None);
    }

    // Mistake caught: `Tdie` and `Tctl` (and an Intel package sensor) of one machine all sent as
    // the processor's temperature, so that one tick holds several values of one quantity and the
    // one kept is the first listed, which is the offset `Tctl`.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_processor_has_one_temperature_the_die_before_the_control_value() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(root, "sys/class/hwmon/hwmon0/name", "k10temp\n");
        write(root, "sys/class/hwmon/hwmon0/temp1_input", "80000\n");
        write(root, "sys/class/hwmon/hwmon0/temp1_label", "Tctl\n");
        write(root, "sys/class/hwmon/hwmon0/temp2_input", "60000\n");
        write(root, "sys/class/hwmon/hwmon0/temp2_label", "Tdie\n");
        write(root, "sys/class/hwmon/hwmon0/power1_input", "30000000\n");
        write(root, "sys/class/hwmon/hwmon1/name", "coretemp\n");
        write(root, "sys/class/hwmon/hwmon1/temp1_input", "50000\n");
        write(root, "sys/class/hwmon/hwmon1/temp1_label", "Package id 0\n");
        write(root, "sys/class/hwmon/hwmon1/power1_input", "10000000\n");
        let readings = read_hwmon(root);
        let temperatures: Vec<f64> = readings
            .iter()
            .filter(|reading| reading.quantity == Quantity::CpuTemp)
            .map(|reading| reading.value)
            .collect();
        assert_eq!(temperatures, vec![60.0]);
        let powers: Vec<f64> = readings
            .iter()
            .filter(|reading| reading.quantity == Quantity::CpuPower)
            .map(|reading| reading.value)
            .collect();
        assert_eq!(powers, vec![30.0]);
    }

    fn journal_line(cursor: &str, micros: u64, message: &str, extra: &str) -> String {
        format!(
            "{{\"__CURSOR\":\"{cursor}\",\"__REALTIME_TIMESTAMP\":\"{micros}\",\"MESSAGE\":\"{message}\"{extra}}}\n"
        )
    }

    #[test]
    fn journal_entries_become_classified_events_and_the_rest_are_ignored() {
        let text = [
            journal_line("c1", 1_765_000_000_000_000, "Out of memory: Killed process 4242 (blender) total-vm:1kB", ""),
            journal_line("c2", 1_765_000_100_000_000, "amdgpu 0000:0a:00.0: amdgpu: GPU reset begin!", ""),
            journal_line("c3", 1_765_000_200_000_000, "blk_update_request: I/O error, dev sda, sector 123", ""),
            journal_line("c4", 1_765_000_300_000_000, "Process 77 (game) of user 1000 dumped core.", ",\"MESSAGE_ID\":\"fc2e22bc6ee647b6b90729ab34a250b1\",\"COREDUMP_COMM\":\"game\",\"COREDUMP_EXE\":\"/home/alice/.steam/game\",\"COREDUMP_SIGNAL_NAME\":\"SIGSEGV\""),
            journal_line("c5", 1_765_000_400_000_000, "usb 1-1: new high-speed USB device", ""),
            "not json\n".to_owned(),
        ]
        .concat();
        let since = OffsetDateTime::from_unix_timestamp(1_765_000_000).expect("valid time");
        let events = parse_journal(&text, since);
        let classes: Vec<_> = events.iter().map(|e| (e.id.as_str(), e.class)).collect();
        assert_eq!(
            classes,
            [
                ("c1", EventClass::OutOfMemory),
                ("c2", EventClass::GpuReset),
                ("c3", EventClass::DiskError),
                ("c4", EventClass::AppCrash)
            ]
        );
        assert_eq!(events[0].executable.as_deref(), Some("blender"));
        assert_eq!(events[3].executable.as_deref(), Some("game"));
        assert!(!format!("{:?}", events[3]).contains("alice"));
        assert!(parse_journal(&text, since + time::Duration::seconds(250)).len() == 1);
        // Output that was cut in the middle of a line was read up to the line before.
        let cut = format!("{text}\n{{\"__CURSOR\":\"c6\",\"__REALTIME_TIMESTAMP\":\"17650005");
        assert_eq!(
            last_journal_time(&cut),
            Some(since + time::Duration::seconds(400))
        );
    }

    // Mistake caught: a limit on lines (`--lines`, which counts from the end and so drops the
    // oldest entries of a long window) or `-k` (the current boot only, which loses the entries of
    // the boot that crashed) put back in the queries; the events after the first cut would be
    // lost or skipped.
    #[test]
    fn the_journal_is_asked_for_every_boot_and_for_no_number_of_lines() {
        let since = OffsetDateTime::from_unix_timestamp(1_765_000_000).expect("valid time");
        for arguments in journal_arguments(since) {
            assert!(arguments.contains(&"--since=@1765000000".to_owned()));
            assert!(arguments.contains(&"--output=json".to_owned()));
            for forbidden in [
                "-k",
                "--dmesg",
                "-n",
                "--lines",
                "-b",
                "--boot",
                "--reverse",
                "-r",
            ] {
                assert!(
                    arguments.iter().all(|argument| {
                        argument != forbidden && !argument.starts_with(&format!("{forbidden}="))
                    }),
                    "{forbidden} in {arguments:?}"
                );
            }
        }
    }

    // Mistake caught: the name of a long-named program cut at fifteen bytes in the event, so that
    // it matches neither the program's own sessions nor the events written another way; or the
    // name of a program under Wine replaced by its loader's.
    #[test]
    fn a_core_dump_names_the_whole_program_when_the_kernel_cut_the_name() {
        // `verylongprogram` is fifteen bytes, the most `comm` holds.
        let cut = dumped_program(Some("verylongprogram"), Some("verylongprogram1"));
        assert_eq!(cut.as_deref(), Some("verylongprogram1"));
        let whole = dumped_program(Some("game"), Some("game"));
        assert_eq!(whole.as_deref(), Some("game"));
        // Not a cut: the name of a program under Wine is not the loader's.
        let wine = dumped_program(Some("Game.exe"), Some("wine64-preloader"));
        assert_eq!(wine.as_deref(), Some("Game.exe"));
        assert_eq!(dumped_program(None, Some("tool")).as_deref(), Some("tool"));
        assert_eq!(dumped_program(None, None), None);
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn inventory_reads_firmware_disks_displays_and_secure_boot_but_not_serials() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(root, "sys/class/dmi/id/bios_version", "F.20\n");
        write(root, "sys/class/dmi/id/board_name", "EX-100 Board\n");
        write(root, "sys/class/dmi/id/board_serial", "BOARD-SERIAL-9\n");
        write(
            root,
            "sys/class/dmi/id/product_serial",
            "PRODUCT-SERIAL-1\n",
        );
        write(root, "sys/block/sda/queue/rotational", "1\n");
        write(root, "sys/block/sda/device/model", "Example Disk 1000\n");
        write(root, "sys/block/sda/device/serial", "WD-SERIAL-5\n");
        write(root, "sys/block/sda/size", "1000000\n");
        write(root, "sys/block/nvme0n1/queue/rotational", "0\n");
        write(root, "sys/block/loop0/size", "8\n");
        write(root, "sys/class/drm/card0-DP-1/status", "connected\n");
        write(
            root,
            "sys/class/drm/card0-DP-1/modes",
            "1920x1080\n1280x720\n",
        );
        write(
            root,
            "sys/class/drm/card0-HDMI-A-1/status",
            "disconnected\n",
        );
        let efi = vec![7u8, 0, 0, 0, 1];
        fs::create_dir_all(root.join("sys/firmware/efi/efivars")).expect("create folders");
        fs::write(
            root.join("sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c"),
            efi,
        )
        .expect("write");
        let mut report = InventoryReport::default();
        inventory_from(&mut report, root);
        let inventory = &report.inventory;
        assert_eq!(inventory.board.bios_version.as_deref(), Some("F.20"));
        assert_eq!(inventory.board.model.as_deref(), Some("EX-100 Board"));
        assert_eq!(inventory.security.secure_boot, Some(true));
        assert_eq!(inventory.disks.len(), 2, "loop devices are not disks");
        assert_eq!(inventory.disks[0].kind.as_deref(), Some("NVMe"));
        assert_eq!(inventory.disks[1].kind.as_deref(), Some("HDD"));
        assert_eq!(inventory.disks[1].size_bytes, Some(512_000_000));
        assert_eq!(
            (inventory.displays[0].width, inventory.displays[0].height),
            (1920, 1080)
        );
        assert_eq!(inventory.displays.len(), 1);
        let all = format!("{report:?}");
        for serial in ["BOARD-SERIAL-9", "PRODUCT-SERIAL-1", "WD-SERIAL-5"] {
            assert!(!all.contains(serial), "{serial} leaked");
        }
    }

    // Mistake caught: a list that could not be read told apart from none by nothing, so that a
    // machine whose disks could not be listed is taken to have lost them; or a machine that
    // really has none (read, and empty) taken to be unreadable for ever.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_list_that_cannot_be_read_is_not_a_list_that_is_empty() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        // The folders of the disks and the displays exist and are empty.
        fs::create_dir_all(root.join("sys/block")).expect("create");
        fs::create_dir_all(root.join("sys/class/drm")).expect("create");
        let mut readable = InventoryReport::default();
        inventory_from(&mut readable, root);
        assert!(!readable.unreadable.contains(&InventoryPart::Disks));
        assert!(!readable.unreadable.contains(&InventoryPart::Displays));

        let nothing = tempfile::tempdir().expect("temp dir");
        let mut unreadable = InventoryReport::default();
        inventory_from(&mut unreadable, nothing.path());
        assert!(unreadable.unreadable.contains(&InventoryPart::Disks));
        assert!(unreadable.unreadable.contains(&InventoryPart::Displays));
        assert!(
            unreadable.unreadable.contains(&InventoryPart::Memory),
            "the firmware table is not readable without root"
        );
    }

    // Mistake caught: the version of the NVIDIA driver given to a card that does not run it, which
    // the session context then takes as the driver of the machine.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_nvidia_driver_version_goes_to_nvidia_cards_only() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(
            root,
            "proc/driver/nvidia/version",
            "NVRM version: NVIDIA UNIX x86_64 Kernel Module  550.54.14  Sun Mar 3 2024\n",
        );
        let card = |name: &str| crate::inventory::GpuInfo {
            name: name.to_owned(),
            vram_bytes: None,
            driver_version: None,
        };
        let mut report = InventoryReport::default();
        report.inventory.gpus = vec![
            card("Example Integrated Graphics"),
            card("NVIDIA GeForce Example 4080"),
        ];
        inventory_from(&mut report, root);
        assert_eq!(report.inventory.gpus[0].driver_version, None);
        assert_eq!(
            report.inventory.gpus[1].driver_version.as_deref(),
            Some("550.54.14")
        );
    }

    #[test]
    fn package_lists_parse_into_names_and_versions() {
        let dpkg = parse_tab_separated("bash\t5.2.21-2\nlibc6\t2.39-0\nbroken line\n");
        assert_eq!(dpkg.len(), 2);
        assert_eq!(dpkg[0].version.as_deref(), Some("5.2.21-2"));
        let pacman = parse_space_separated("linux 6.12.1.arch1-1\nsteam 1.0.0.81-1\n");
        assert_eq!(pacman[1].name, "steam");
        assert_eq!(
            parse_nvidia_version(
                "NVRM version: NVIDIA UNIX x86_64 Kernel Module  550.54.14  Sun Mar 3 2024"
            )
            .as_deref(),
            Some("550.54.14")
        );
    }
}
