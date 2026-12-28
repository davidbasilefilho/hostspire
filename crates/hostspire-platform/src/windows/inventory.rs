//! The parts of the inventory only Windows answers: firmware, memory modules, drivers, disks,
//! displays, security features and installed software.

use std::collections::HashMap;

use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY};
use wmi::{Variant, WMIConnection};

use super::{displays, firmware};
use crate::inventory::{
    DiskInfo, DisplayInfo, InventoryPart, InventoryReport, MemoryModuleInfo, SoftwareInfo,
    tidy_software,
};

const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
const DISPLAY_CLASS: &str =
    r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";

fn machine() -> RegKey {
    RegKey::predef(HKEY_LOCAL_MACHINE)
}

/// Adds everything the registry, the firmware and WMI know.
pub(crate) fn inventory(report: &mut InventoryReport) {
    windows_release(report);
    firmware_parts(report);
    gpu_drivers(report);
    disks(report);
    displays(report);
    security(report);
    report.inventory.software = software(report);
}

fn windows_release(report: &mut InventoryReport) {
    let key = machine().open_subkey_with_flags(CURRENT_VERSION, KEY_READ);
    let Ok(key) = key else {
        report.note("os", "the Windows release information is not readable");
        return;
    };
    let os = &mut report.inventory.os;
    if let Ok(version) = key.get_value::<String, _>("DisplayVersion") {
        os.version = Some(version);
    }
    if let Ok(build) = key.get_value::<String, _>("CurrentBuildNumber") {
        os.build = Some(match key.get_value::<u32, _>("UBR") {
            Ok(revision) => format!("{build}.{revision}"),
            Err(_) => build,
        });
    }
}

fn firmware_parts(report: &mut InventoryReport) {
    match firmware::smbios() {
        Ok(smbios) => {
            let board = &mut report.inventory.board;
            board.bios_version = smbios.bios_version;
            board.bios_date = smbios.bios_date;
            if board.vendor.is_none() {
                board.vendor = smbios.board_vendor;
            }
            if board.model.is_none() {
                board.model = smbios.board_model;
            }
            report.inventory.memory = smbios
                .memory
                .into_iter()
                .map(|module| MemoryModuleInfo {
                    slot: module.slot,
                    size_bytes: module.size_bytes,
                    part_number: module.part_number,
                    rated_mts: module.rated_mts,
                    configured_mts: module.configured_mts,
                })
                .collect();
            if report.inventory.memory.is_empty() {
                report.note("memory", "the firmware lists no installed memory module");
            }
        }
        Err(reason) => report.note_unreadable(InventoryPart::Memory, "firmware", reason),
    }
}

/// The driver version is in the display class key of the registry, next to the adapter's name.
fn gpu_drivers(report: &mut InventoryReport) {
    let Ok(class) = machine().open_subkey_with_flags(DISPLAY_CLASS, KEY_READ) else {
        report.note("gpu", "the display driver registry is not readable");
        return;
    };
    let mut versions: Vec<(String, String)> = Vec::new();
    for name in class.enum_keys().flatten() {
        let Ok(adapter) = class.open_subkey_with_flags(&name, KEY_READ) else {
            continue;
        };
        if let (Ok(description), Ok(version)) = (
            adapter.get_value::<String, _>("DriverDesc"),
            adapter.get_value::<String, _>("DriverVersion"),
        ) {
            versions.push((description, version));
        }
    }
    for gpu in &mut report.inventory.gpus {
        gpu.driver_version = versions
            .iter()
            .find(|(description, _)| description.eq_ignore_ascii_case(&gpu.name))
            .map(|(_, version)| version.clone());
    }
}

fn number(value: &Variant) -> Option<u64> {
    match value {
        Variant::UI1(n) => Some(u64::from(*n)),
        Variant::UI2(n) => Some(u64::from(*n)),
        Variant::UI4(n) => Some(u64::from(*n)),
        Variant::UI8(n) => Some(*n),
        Variant::I4(n) => u64::try_from(*n).ok(),
        Variant::I8(n) => u64::try_from(*n).ok(),
        Variant::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn text(value: &Variant) -> Option<String> {
    match value {
        Variant::String(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
        _ => None,
    }
}

fn disks(report: &mut InventoryReport) {
    // Only the columns named here are fetched, so that serial numbers are never read.
    let rows: Result<Vec<HashMap<String, Variant>>, String> =
        WMIConnection::with_namespace_path(r"ROOT\Microsoft\Windows\Storage")
            .and_then(|connection| {
                connection.raw_query(
                    "SELECT FriendlyName, MediaType, BusType, Size FROM MSFT_PhysicalDisk",
                )
            })
            .map_err(|error| error.to_string());
    match rows {
        Ok(rows) => {
            report.inventory.disks = rows
                .iter()
                .map(|row| DiskInfo {
                    model: row.get("FriendlyName").and_then(text),
                    kind: disk_kind(
                        row.get("MediaType").and_then(number),
                        row.get("BusType").and_then(number),
                    ),
                    size_bytes: row.get("Size").and_then(number).filter(|size| *size > 0),
                })
                .collect();
        }
        Err(error) => report.note_unreadable(
            InventoryPart::Disks,
            "disks",
            format!("the disk list could not be read: {error}"),
        ),
    }
}

/// `MediaType` 3 is a hard disk and 4 a solid-state drive; `BusType` 17 is NVMe.
pub(crate) fn disk_kind(media_type: Option<u64>, bus_type: Option<u64>) -> Option<String> {
    match (bus_type, media_type) {
        (Some(17), _) => Some("NVMe".to_owned()),
        (_, Some(3)) => Some("HDD".to_owned()),
        (_, Some(4)) => Some("SSD".to_owned()),
        _ => None,
    }
}

fn displays(report: &mut InventoryReport) {
    report.inventory.displays = displays::attached()
        .into_iter()
        .map(|display| DisplayInfo {
            name: display.name,
            width: display.width,
            height: display.height,
            // A frequency of 0 or 1 means the hardware default, not a rate.
            refresh_hz: (display.frequency > 1).then(|| f64::from(display.frequency)),
        })
        .collect();
    if report.inventory.displays.is_empty() {
        report.note("displays", "no display is attached to the desktop");
    }
}

fn security(report: &mut InventoryReport) {
    let secure_boot = machine()
        .open_subkey_with_flags(
            r"SYSTEM\CurrentControlSet\Control\SecureBoot\State",
            KEY_READ,
        )
        .and_then(|key| key.get_value::<u32, _>("UEFISecureBootEnabled"));
    match secure_boot {
        Ok(value) => report.inventory.security.secure_boot = Some(value != 0),
        Err(_) => report.note(
            "security",
            "Secure Boot state is not exposed by this firmware",
        ),
    }
    let integrity = machine()
        .open_subkey_with_flags(
            r"SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity",
            KEY_READ,
        )
        .and_then(|key| key.get_value::<u32, _>("Enabled"));
    match integrity {
        Ok(value) => report.inventory.security.memory_integrity = Some(value != 0),
        Err(_) => report.note(
            "security",
            "memory integrity is not configured, so its state is not recorded",
        ),
    }
}

fn software(report: &mut InventoryReport) -> Vec<SoftwareInfo> {
    let mut found = Vec::new();
    let roots = [
        (HKEY_LOCAL_MACHINE, KEY_READ),
        (HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_32KEY),
        (HKEY_CURRENT_USER, KEY_READ),
    ];
    let mut readable = false;
    for (hive, flags) in roots {
        let Ok(uninstall) = RegKey::predef(hive).open_subkey_with_flags(UNINSTALL, flags) else {
            continue;
        };
        readable = true;
        for name in uninstall.enum_keys().flatten() {
            let Ok(entry) = uninstall.open_subkey_with_flags(&name, KEY_READ) else {
                continue;
            };
            // Components of other programs and updates are not software the person installed.
            let component = entry.get_value::<u32, _>("SystemComponent").unwrap_or(0) != 0;
            let child = entry.get_value::<String, _>("ParentKeyName").is_ok();
            if component || child {
                continue;
            }
            if let Ok(display) = entry.get_value::<String, _>("DisplayName") {
                found.push(SoftwareInfo {
                    name: display.trim().to_owned(),
                    version: entry
                        .get_value::<String, _>("DisplayVersion")
                        .ok()
                        .map(|version| version.trim().to_owned())
                        .filter(|version| !version.is_empty()),
                });
            }
        }
    }
    if !readable {
        report.note_unreadable(
            InventoryPart::Software,
            "software",
            "the installed program list is not readable",
        );
    }
    tidy_software(found)
}
