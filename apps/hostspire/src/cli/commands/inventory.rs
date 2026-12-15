//! `hostspire inventory`: what the machine is made of.
//!
//! The answer is the latest inventory the service stored. Without one the machine is read now,
//! which says why each part that cannot be read is missing. A part that is not known is shown as
//! `unavailable`, never as an empty value or a zero.

use serde_json::json;

use crate::cli::args::InventoryArgs;
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::output::format::{self, utc};
use crate::cli::output::{Cell, Column, Output, Page, Table, Tone};
use crate::collect::Redactor;
use crate::collect::inventory::collect as read_machine;
use crate::model::Inventory;

/// A value that may not be known: its text, or `unavailable`.
fn known<T: ToString>(value: Option<T>) -> Cell {
    match value {
        Some(value) => Cell::plain(value.to_string()),
        None => Cell::tone("unavailable", Tone::Quiet),
    }
}

/// A size in bytes that may not be known.
fn size(bytes: Option<u64>) -> Cell {
    known(bytes.map(|bytes| format::bytes(bytes as f64)))
}

/// A setting that is on, off or not known.
fn switch(value: Option<bool>) -> Cell {
    known(value.map(|on| if on { "on" } else { "off" }))
}

/// Writes a section: its title and either its table or a line that says it is unavailable.
fn section(page: &mut Page, title: &str, table: Option<Table>) {
    page.title(title);
    match table {
        Some(table) => page.table(&table),
        None => page.text("unavailable: nothing could be read"),
    }
}

/// Writes the inventory onto the page.
fn render(page: &mut Page, inventory: &Inventory, software: bool) {
    let os = &inventory.os;
    let system = [
        Some(os.name.as_str()).filter(|name| !name.is_empty()),
        os.version.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    let cpu = &inventory.cpu;
    let board = &inventory.board;
    page.title("System");
    page.fields(&[
        (
            "Operating system",
            known((!system.is_empty()).then_some(system)),
        ),
        ("Build", known(os.build.as_deref())),
        ("Kernel", known(os.kernel.as_deref())),
        (
            "Architecture",
            known((!os.arch.is_empty()).then_some(os.arch.as_str())),
        ),
        (
            "Processor",
            known((!cpu.model.is_empty()).then_some(cpu.model.as_str())),
        ),
        (
            "Cores",
            known(
                cpu.physical_cores
                    .zip(cpu.logical_cores)
                    .map(|(physical, logical)| format!("{physical} physical, {logical} logical")),
            ),
        ),
        ("Memory", size(inventory.memory_total_bytes)),
        ("Board vendor", known(board.vendor.as_deref())),
        ("Board model", known(board.model.as_deref())),
        ("BIOS version", known(board.bios_version.as_deref())),
        ("BIOS date", known(board.bios_date.as_deref())),
        ("Secure boot", switch(inventory.security.secure_boot)),
        (
            "Memory integrity",
            switch(inventory.security.memory_integrity),
        ),
    ]);

    let modules = (!inventory.memory.is_empty()).then(|| {
        let mut table = Table::new(vec![
            Column::left("Slot"),
            Column::right("Size"),
            Column::left("Part"),
            Column::right("Rated"),
            Column::right("Configured"),
        ]);
        for module in &inventory.memory {
            let speed = |mts: Option<u32>| known(mts.map(|mts| format!("{mts} MT/s")));
            table.push(vec![
                known(module.slot.as_deref()),
                size(module.size_bytes),
                known(module.part_number.as_deref()),
                speed(module.rated_mts),
                speed(module.configured_mts),
            ]);
        }
        table
    });
    section(page, "Memory modules", modules);

    let gpus = (!inventory.gpus.is_empty()).then(|| {
        let mut table = Table::new(vec![
            Column::left("Graphics").flexible(),
            Column::right("Video memory"),
            Column::left("Driver"),
        ]);
        for gpu in &inventory.gpus {
            table.push(vec![
                Cell::plain(&gpu.name),
                size(gpu.vram_bytes),
                known(gpu.driver_version.as_deref()),
            ]);
        }
        table
    });
    section(page, "Graphics", gpus);

    let disks = (!inventory.disks.is_empty()).then(|| {
        let mut table = Table::new(vec![
            Column::left("Disk").flexible(),
            Column::left("Type"),
            Column::right("Size"),
        ]);
        for disk in &inventory.disks {
            table.push(vec![
                known(disk.model.as_deref()),
                known(disk.kind.as_deref()),
                size(disk.size_bytes),
            ]);
        }
        table
    });
    section(page, "Disks", disks);

    let displays = (!inventory.displays.is_empty()).then(|| {
        let mut table = Table::new(vec![
            Column::left("Display").flexible(),
            Column::right("Resolution"),
            Column::right("Refresh"),
        ]);
        for display in &inventory.displays {
            table.push(vec![
                known(display.name.as_deref()),
                Cell::plain(format!("{} x {}", display.width, display.height)),
                known(display.refresh_hz.map(|hz| format!("{hz:.0} Hz"))),
            ]);
        }
        table
    });
    section(page, "Displays", displays);

    let toolchains = (!inventory.toolchains.is_empty()).then(|| {
        let mut table = Table::new(vec![Column::left("Toolchain"), Column::left("Version")]);
        for toolchain in &inventory.toolchains {
            table.push(vec![
                Cell::plain(&toolchain.name),
                Cell::plain(&toolchain.version),
            ]);
        }
        table
    });
    section(page, "Toolchains", toolchains);

    page.title("Software");
    if software {
        let mut table = Table::new(vec![
            Column::left("Program").flexible(),
            Column::left("Version"),
        ]);
        for program in &inventory.software {
            table.push(vec![
                Cell::plain(&program.name),
                known(program.version.as_deref()),
            ]);
        }
        page.table(&table);
    } else {
        page.text(&format!(
            "{} programs installed; list them with `hostspire inventory --software`.",
            inventory.software.len()
        ));
    }
}

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Store`] when the database exists and cannot be read.
pub fn run(ctx: &Context, args: &InventoryArgs, out: &mut Output) -> Result<(), CliError> {
    let clock = out.clock();
    let stored = match ctx.read_store()? {
        Some(store) => store.latest_inventory()?,
        None => None,
    };
    let mut notes = Vec::new();
    let mut page = out.page();
    let (recorded, inventory, unavailable) = match stored {
        Some((at, inventory)) => {
            page.text(&format!(
                "Recorded by the service on {}.",
                clock.minutes(at)
            ));
            notes.push(
                "Parts shown as unavailable could not be read on this machine; `hostspire doctor` says why."
                    .to_owned(),
            );
            (Some(at), inventory, Vec::new())
        }
        None => {
            page.text("Read from this machine now: the service has not stored an inventory yet.");
            let collection = read_machine(&Redactor::for_this_machine());
            let unavailable: Vec<(String, String)> = collection
                .report
                .problems()
                .map(|(source, reason)| (source.to_owned(), reason.to_owned()))
                .collect();
            for (source, reason) in &unavailable {
                notes.push(format!("{source} is unavailable: {reason}"));
            }
            (None, collection.inventory, unavailable)
        }
    };
    render(&mut page, &inventory, args.software);
    let data = json!({
        "source": if recorded.is_some() { "stored" } else { "live" },
        "recorded_at": recorded.map(utc),
        "inventory": serde_json::to_value(&inventory)?,
        "unavailable": unavailable
            .iter()
            .map(|(source, reason)| json!({ "source": source, "reason": reason }))
            .collect::<Vec<_>>(),
    });
    out.result("inventory", ctx.now, &data, &page, &notes)
}
