//! The inventory: what the machine is made of, in the model's form, and what changed in it.

use crate::model::{
    Board, Cpu, Disk, Display, Event, EventKind, Gpu, Inventory, MemoryModule, Os, SecurityState,
    Severity, Software, Toolchain,
};
use hostspire_platform::InventoryReport;
use time::OffsetDateTime;

use crate::collect::privacy::Redactor;
use crate::collect::report::SourceReport;

/// The inventory of this machine and which parts of it could not be read.
#[derive(Debug, Clone, PartialEq)]
pub struct InventoryCollection {
    /// What could be read; what could not is absent (`None`, or an empty list).
    pub inventory: Inventory,
    /// Which sources failed and why.
    pub report: SourceReport,
}

/// Reads the inventory of this machine. This runs commands and reads system tables, so it is
/// done at start and then rarely.
#[must_use]
pub fn collect(redactor: &Redactor) -> InventoryCollection {
    convert(hostspire_platform::collect_inventory(), redactor)
}

/// The model's inventory from the platform's, with the names of the user and of the machine
/// removed from every text.
#[must_use]
pub fn convert(report: InventoryReport, redactor: &Redactor) -> InventoryCollection {
    let clean = |text: &str| redactor.names(text);
    let clean_option = |text: Option<String>| text.map(|text| redactor.names(&text));
    let platform = report.inventory;
    let inventory = Inventory {
        os: Os {
            name: clean(&platform.os.name),
            version: clean_option(platform.os.version),
            build: clean_option(platform.os.build),
            kernel: clean_option(platform.os.kernel),
            arch: clean(&platform.os.arch),
        },
        cpu: Cpu {
            model: clean(&platform.cpu.model),
            physical_cores: platform.cpu.physical_cores,
            logical_cores: platform.cpu.logical_cores,
        },
        board: Board {
            vendor: clean_option(platform.board.vendor),
            model: clean_option(platform.board.model),
            bios_version: clean_option(platform.board.bios_version),
            bios_date: clean_option(platform.board.bios_date),
        },
        memory: platform
            .memory
            .into_iter()
            .map(|module| MemoryModule {
                slot: clean_option(module.slot),
                size_bytes: module.size_bytes,
                part_number: clean_option(module.part_number),
                rated_mts: module.rated_mts,
                configured_mts: module.configured_mts,
            })
            .collect(),
        memory_total_bytes: platform.memory_total_bytes,
        gpus: platform
            .gpus
            .into_iter()
            .map(|gpu| Gpu {
                name: clean(&gpu.name),
                vram_bytes: gpu.vram_bytes,
                driver_version: clean_option(gpu.driver_version),
            })
            .collect(),
        disks: platform
            .disks
            .into_iter()
            .map(|disk| Disk {
                model: clean_option(disk.model),
                kind: clean_option(disk.kind),
                size_bytes: disk.size_bytes,
            })
            .collect(),
        displays: platform
            .displays
            .into_iter()
            .map(|display| Display {
                name: clean_option(display.name),
                width: display.width,
                height: display.height,
                refresh_hz: display.refresh_hz,
            })
            .collect(),
        security: SecurityState {
            secure_boot: platform.security.secure_boot,
            memory_integrity: platform.security.memory_integrity,
        },
        toolchains: platform
            .toolchains
            .into_iter()
            .map(|toolchain| Toolchain {
                name: clean(&toolchain.name),
                version: clean(&toolchain.version),
            })
            .collect(),
        software: platform
            .software
            .into_iter()
            .map(|software| Software {
                name: clean(&software.name),
                version: clean_option(software.version),
            })
            .collect(),
    };
    let mut sources = SourceReport::default();
    sources.note_diagnostics("inventory", &report.diagnostics, redactor);
    InventoryCollection {
        inventory,
        report: sources,
    }
}

fn change(at: OffsetDateTime, what: &str, summary: String) -> Event {
    let slug: String = what
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    Event {
        key: format!("change-{slug}-{}", at.unix_timestamp()),
        at,
        kind: EventKind::Change,
        severity: Severity::Info,
        source: "inventory".to_owned(),
        summary,
        executable: None,
        session: None,
    }
}

/// An event when a value that could be read both times is not the same.
fn compare(
    events: &mut Vec<Event>,
    at: OffsetDateTime,
    what: &str,
    old: Option<&str>,
    new: Option<&str>,
) {
    if let (Some(old), Some(new)) = (old, new)
        && old != new
    {
        events.push(change(
            at,
            what,
            format!("{what} changed from {old} to {new}"),
        ));
    }
}

fn flag(value: Option<bool>) -> Option<&'static str> {
    value.map(|on| if on { "on" } else { "off" })
}

/// Names of parts that are in `from` and not in `other`, counting repeats.
fn missing_from(from: &[String], other: &[String]) -> Vec<String> {
    let mut remaining: Vec<&String> = other.iter().collect();
    let mut missing = Vec::new();
    for name in from {
        match remaining.iter().position(|candidate| *candidate == name) {
            Some(position) => {
                remaining.remove(position);
            }
            None => missing.push(name.clone()),
        }
    }
    missing
}

fn parts(events: &mut Vec<Event>, at: OffsetDateTime, kind: &str, old: &[String], new: &[String]) {
    for name in missing_from(new, old) {
        events.push(change(
            at,
            &format!("{kind} added {name}"),
            format!("{kind} added: {name}"),
        ));
    }
    for name in missing_from(old, new) {
        events.push(change(
            at,
            &format!("{kind} removed {name}"),
            format!("{kind} removed: {name}"),
        ));
    }
}

/// What changed from `old` to `new`, as events at `at`, so that a shift in performance can be
/// tied to its cause: the operating system and its build, the BIOS, the memory speed, the
/// graphics driver, the processor, the Secure Boot and memory integrity state, and graphics
/// cards, disks and memory modules that were added or removed.
///
/// A value that could be read in only one of the two inventories is not a change: a source that
/// stopped working is not a new BIOS.
#[must_use]
pub fn changes(old: &Inventory, new: &Inventory, at: OffsetDateTime) -> Vec<Event> {
    let mut events = Vec::new();
    compare(
        &mut events,
        at,
        "operating system version",
        old.os.version.as_deref(),
        new.os.version.as_deref(),
    );
    compare(
        &mut events,
        at,
        "operating system build",
        old.os.build.as_deref(),
        new.os.build.as_deref(),
    );
    compare(
        &mut events,
        at,
        "kernel",
        old.os.kernel.as_deref(),
        new.os.kernel.as_deref(),
    );
    compare(
        &mut events,
        at,
        "BIOS version",
        old.board.bios_version.as_deref(),
        new.board.bios_version.as_deref(),
    );
    compare(
        &mut events,
        at,
        "processor",
        Some(old.cpu.model.as_str()),
        Some(new.cpu.model.as_str()),
    );
    compare(
        &mut events,
        at,
        "Secure Boot",
        flag(old.security.secure_boot),
        flag(new.security.secure_boot),
    );
    compare(
        &mut events,
        at,
        "memory integrity",
        flag(old.security.memory_integrity),
        flag(new.security.memory_integrity),
    );

    for after in &new.memory {
        let before = old
            .memory
            .iter()
            .find(|module| module.slot.is_some() && module.slot == after.slot);
        if let (Some(before), Some(slot)) = (before, after.slot.as_deref()) {
            let speed =
                |module: &MemoryModule| module.configured_mts.map(|mts| format!("{mts} MT/s"));
            compare(
                &mut events,
                at,
                &format!("memory speed of {slot}"),
                speed(before).as_deref(),
                speed(after).as_deref(),
            );
        }
    }
    let module = |module: &MemoryModule| {
        format!(
            "{} {}",
            module.slot.as_deref().unwrap_or("?"),
            module.part_number.as_deref().unwrap_or("?")
        )
    };
    parts(
        &mut events,
        at,
        "memory module",
        &old.memory.iter().map(module).collect::<Vec<_>>(),
        &new.memory.iter().map(module).collect::<Vec<_>>(),
    );

    for after in &new.gpus {
        if let Some(before) = old.gpus.iter().find(|gpu| gpu.name == after.name) {
            compare(
                &mut events,
                at,
                &format!("graphics driver of {}", after.name),
                before.driver_version.as_deref(),
                after.driver_version.as_deref(),
            );
        }
    }
    let names = |gpus: &[Gpu]| gpus.iter().map(|gpu| gpu.name.clone()).collect::<Vec<_>>();
    parts(
        &mut events,
        at,
        "graphics card",
        &names(old.gpus.as_slice()),
        &names(new.gpus.as_slice()),
    );

    let disks = |disks: &[Disk]| {
        disks
            .iter()
            .filter_map(|disk| disk.model.clone())
            .collect::<Vec<_>>()
    };
    parts(
        &mut events,
        at,
        "disk",
        &disks(old.disks.as_slice()),
        &disks(new.disks.as_slice()),
    );
    events
}

#[cfg(test)]
mod tests {
    use hostspire_platform::{
        BoardInfo, CpuInfo, DiskInfo, GpuInfo, Inventory as Platform, MemoryModuleInfo, OsInfo,
        SoftwareInfo,
    };

    use super::*;

    fn inventory() -> Inventory {
        Inventory {
            os: Os {
                name: "Example OS".to_owned(),
                version: Some("11".to_owned()),
                build: Some("26100.1".to_owned()),
                kernel: None,
                arch: "x86_64".to_owned(),
            },
            cpu: Cpu {
                model: "Example CPU".to_owned(),
                physical_cores: Some(8),
                logical_cores: Some(16),
            },
            board: Board {
                vendor: Some("Example".to_owned()),
                model: Some("Board".to_owned()),
                bios_version: Some("F12".to_owned()),
                bios_date: None,
            },
            memory: vec![MemoryModule {
                slot: Some("A1".to_owned()),
                size_bytes: Some(1 << 34),
                part_number: Some("PART-1".to_owned()),
                rated_mts: Some(6000),
                configured_mts: Some(4800),
            }],
            memory_total_bytes: Some(1 << 34),
            gpus: vec![Gpu {
                name: "Example GPU".to_owned(),
                vram_bytes: Some(1 << 33),
                driver_version: Some("31.0.101.1".to_owned()),
            }],
            disks: vec![Disk {
                model: Some("Example Disk".to_owned()),
                kind: Some("SSD".to_owned()),
                size_bytes: Some(1 << 40),
            }],
            displays: Vec::new(),
            security: SecurityState {
                secure_boot: Some(true),
                memory_integrity: None,
            },
            toolchains: Vec::new(),
            software: Vec::new(),
        }
    }

    fn at() -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH
    }

    // Mistake caught: a changed BIOS, driver, build, memory speed or part not recorded with the
    // old and new value, which is what ties a shift in performance to its cause.
    #[test]
    fn a_changed_part_is_an_event_with_the_old_and_the_new_value() {
        let old = inventory();
        let mut new = inventory();
        new.board.bios_version = Some("F13".to_owned());
        new.os.build = Some("26100.2".to_owned());
        new.memory[0].configured_mts = Some(6000);
        new.gpus[0].driver_version = Some("31.0.101.2".to_owned());
        new.security.secure_boot = Some(false);
        let events = changes(&old, &new, at());
        let summaries: Vec<&str> = events.iter().map(|event| event.summary.as_str()).collect();
        for expected in [
            "BIOS version changed from F12 to F13",
            "operating system build changed from 26100.1 to 26100.2",
            "memory speed of A1 changed from 4800 MT/s to 6000 MT/s",
            "graphics driver of Example GPU changed from 31.0.101.1 to 31.0.101.2",
            "Secure Boot changed from on to off",
        ] {
            assert!(summaries.contains(&expected), "{expected} in {summaries:?}");
        }
        assert_eq!(events.len(), 5);
        assert!(events.iter().all(|event| event.kind == EventKind::Change));
        let keys: std::collections::HashSet<&String> =
            events.iter().map(|event| &event.key).collect();
        assert_eq!(keys.len(), 5, "each change has its own key");
        assert!(changes(&old, &old, at()).is_empty());
    }

    // Mistake caught: a value that could not be read (a source that stopped working) taken for a
    // hardware change, and parts that come and go not noticed.
    #[test]
    fn unreadable_is_not_changed_and_added_and_removed_parts_are_noticed() {
        let old = inventory();
        let mut new = inventory();
        new.board.bios_version = None;
        new.gpus[0].driver_version = None;
        new.security.secure_boot = None;
        assert!(changes(&old, &new, at()).is_empty());

        new.gpus.push(Gpu {
            name: "Second GPU".to_owned(),
            vram_bytes: None,
            driver_version: None,
        });
        new.disks.clear();
        let summaries: Vec<String> = changes(&old, &new, at())
            .into_iter()
            .map(|e| e.summary)
            .collect();
        assert_eq!(
            summaries,
            vec![
                "graphics card added: Second GPU".to_owned(),
                "disk removed: Example Disk".to_owned()
            ]
        );
    }

    // Mistake caught: the user's or the machine's name leaving in the inventory (a disk or
    // software named after them), or fields of the platform's inventory lost on the way to the
    // model's.
    #[test]
    fn the_conversion_keeps_the_fields_and_removes_the_names() {
        let redactor = Redactor::new(&hostspire_platform::Identity {
            user_names: vec!["alice".to_owned()],
            home_dirs: Vec::new(),
            host_names: vec!["ALICE-PC".to_owned()],
        });
        let report = InventoryReport {
            inventory: Platform {
                os: OsInfo {
                    name: "Example OS".to_owned(),
                    version: Some("11".to_owned()),
                    build: Some("1".to_owned()),
                    kernel: None,
                    arch: "x86_64".to_owned(),
                },
                cpu: CpuInfo {
                    model: "Example CPU".to_owned(),
                    physical_cores: Some(4),
                    logical_cores: Some(8),
                },
                board: BoardInfo::default(),
                memory: vec![MemoryModuleInfo {
                    slot: Some("A1".to_owned()),
                    size_bytes: Some(8),
                    part_number: None,
                    rated_mts: None,
                    configured_mts: Some(3200),
                }],
                memory_total_bytes: Some(8),
                gpus: vec![GpuInfo {
                    name: "Example GPU".to_owned(),
                    vram_bytes: Some(2),
                    driver_version: Some("1.2.3".to_owned()),
                }],
                disks: vec![DiskInfo {
                    model: Some("Alice Backup Disk".to_owned()),
                    kind: None,
                    size_bytes: Some(1),
                }],
                software: vec![SoftwareInfo {
                    name: "Notes of alice".to_owned(),
                    version: Some("2".to_owned()),
                }],
                ..Platform::default()
            },
            diagnostics: vec![hostspire_platform::Diagnostic {
                source: "smbios",
                reason: "alice may not read it".to_owned(),
            }],
        };
        let collection = convert(report, &redactor);
        let inventory = collection.inventory;
        assert_eq!(inventory.cpu.logical_cores, Some(8));
        assert_eq!(inventory.memory[0].configured_mts, Some(3200));
        assert_eq!(inventory.gpus[0].driver_version.as_deref(), Some("1.2.3"));
        assert_eq!(
            inventory.disks[0].model.as_deref(),
            Some("<user> Backup Disk")
        );
        assert_eq!(inventory.software[0].name, "Notes of <user>");
        assert_eq!(collection.report.problems().count(), 1);
        assert!(
            collection
                .report
                .problems()
                .all(|(_, reason)| !reason.contains("alice"))
        );
    }
}
