//! Reads this machine with the collector and prints what it found, to see on a real machine what
//! the collector reads and what it costs. Nothing is stored or sent.
//!
//! It prints the inventory, the games installed, the stability events of the last day, one minute
//! of readings taken every two seconds (the last tick in full, so the GPU temperature, power and
//! clock can be checked), the sessions that opened, which sources work and why the others do not,
//! and the CPU and memory this process used while doing it.
//!
//! Run it with `cargo run --release -p hostspire-collect --example probe`.

use std::error::Error;
use std::io::Write;
use std::time::Duration;

use hostspire_collect::stability::{Cursor, StabilityConfig, StabilityReader};
use hostspire_collect::{Availability, Collector, CollectorConfig, GameLibrary, Redactor};
use hostspire_model::OffsetDateTime;

/// How many ticks are taken, and the time between them: one minute at two seconds.
const TICKS: u32 = 30;
const INTERVAL: Duration = Duration::from_secs(2);

fn mebibytes(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut out = std::io::stdout().lock();
    let own = std::env::current_exe()?
        .file_stem()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    // Every program is listed, so that this process is found among them.
    let mut collector = Collector::new(CollectorConfig {
        top_processes: usize::MAX,
        ..CollectorConfig::default()
    });

    writeln!(out, "== inventory")?;
    let collection = collector.inventory();
    let inventory = &collection.inventory;
    writeln!(
        out,
        "system: {} {} {}",
        inventory.os.name,
        inventory.os.version.as_deref().unwrap_or("?"),
        inventory.os.build.as_deref().unwrap_or("")
    )?;
    writeln!(
        out,
        "cpu: {} ({:?} cores, {:?} threads)",
        inventory.cpu.model, inventory.cpu.physical_cores, inventory.cpu.logical_cores
    )?;
    writeln!(
        out,
        "board: {} {} (BIOS {})",
        inventory.board.vendor.as_deref().unwrap_or("?"),
        inventory.board.model.as_deref().unwrap_or("?"),
        inventory.board.bios_version.as_deref().unwrap_or("?")
    )?;
    writeln!(
        out,
        "memory: {:.1} GiB in {} modules",
        inventory.memory_total_bytes.map_or(0.0, mebibytes) / 1024.0,
        inventory.memory.len()
    )?;
    for gpu in &inventory.gpus {
        writeln!(
            out,
            "gpu: {} ({:.1} GiB, driver {})",
            gpu.name,
            gpu.vram_bytes.map_or(0.0, mebibytes) / 1024.0,
            gpu.driver_version.as_deref().unwrap_or("?")
        )?;
    }
    writeln!(
        out,
        "{} disks, {} displays, {} toolchains, {} installed programs; secure boot {:?}, memory integrity {:?}",
        inventory.disks.len(),
        inventory.displays.len(),
        inventory.toolchains.len(),
        inventory.software.len(),
        inventory.security.secure_boot,
        inventory.security.memory_integrity
    )?;
    for (source, reason) in collection.report.problems() {
        writeln!(out, "not available: {source}: {reason}")?;
    }

    writeln!(out, "== games")?;
    let loaded = GameLibrary::load(&hostspire_platform::game_roots());
    writeln!(out, "{} games installed", loaded.library.games().len())?;
    for game in loaded.library.games() {
        writeln!(out, "game: {} ({})", game.name, game.key())?;
    }
    for (store, reason) in &loaded.problems {
        writeln!(out, "not available: {store}: {reason}")?;
    }

    writeln!(out, "== stability events of the last day")?;
    let reader = StabilityReader::new(Redactor::for_this_machine(), StabilityConfig::default());
    let now = OffsetDateTime::now_utc();
    let read = reader.read(&Cursor::new(), now);
    let since = now - time::Duration::days(1);
    let recent: Vec<_> = read
        .events
        .iter()
        .filter(|event| event.at >= since)
        .collect();
    writeln!(
        out,
        "{} events in the last day ({} in the last seven days)",
        recent.len(),
        read.events.len()
    )?;
    for event in recent.iter().rev().take(10) {
        writeln!(
            out,
            "{} {:?} {:?} {}: {}",
            event.at, event.severity, event.kind, event.source, event.summary
        )?;
    }
    for (source, reason) in read.report.problems() {
        writeln!(out, "not available: {source}: {reason}")?;
    }

    writeln!(out, "== {TICKS} ticks, one every {} s", INTERVAL.as_secs())?;
    let mut cost: Vec<(f64, u64)> = Vec::new();
    let mut opened = 0usize;
    let mut closed = 0usize;
    let mut last = None;
    for tick in 0..TICKS {
        if tick > 0 {
            std::thread::sleep(INTERVAL);
        }
        let collected = collector.tick(OffsetDateTime::now_utc());
        opened += collected.sessions.opened.len();
        closed += collected.sessions.closed.len();
        if let Some(usage) = collected.usage.iter().find(|usage| usage.executable == own) {
            cost.push((usage.cpu_percent, usage.memory_bytes));
        }
        last = Some(collected);
    }
    if let Some(collected) = last {
        writeln!(
            out,
            "-- the last tick: {} readings",
            collected.sample.readings.len()
        )?;
        for reading in &collected.sample.readings {
            // The per-core readings repeat for every core and say little here.
            if matches!(
                reading.metric,
                hostspire_model::Metric::CpuCoreUtil | hostspire_model::Metric::CpuCoreClock
            ) {
                continue;
            }
            writeln!(
                out,
                "{:?} {} = {:.2}",
                reading.metric,
                reading.label.as_deref().unwrap_or("-"),
                reading.value
            )?;
        }
        writeln!(out, "-- the biggest users of CPU, memory and GPU")?;
        for usage in collected.usage.iter().take(10) {
            writeln!(
                out,
                "{}: {} processes, {:.2} % CPU, {:.1} MiB, GPU {:?}",
                usage.executable,
                usage.processes,
                usage.cpu_percent,
                mebibytes(usage.memory_bytes),
                usage.gpu_percent
            )?;
        }
        writeln!(out, "-- sources")?;
        for line in collected.report.lines() {
            match &line.availability {
                Availability::Working => writeln!(out, "working: {}", line.name)?,
                Availability::Unavailable { reason } => {
                    writeln!(out, "not available: {}: {reason}", line.name)?;
                }
            }
        }
    }
    writeln!(out, "-- sessions: {opened} opened, {closed} closed")?;
    for record in collector.open_sessions() {
        writeln!(
            out,
            "open: {} ({:?}), {} s in the foreground",
            record.program.activity.name, record.program.activity.kind, record.foreground_seconds
        )?;
    }

    writeln!(out, "== what this process cost")?;
    if cost.is_empty() {
        writeln!(out, "this process was not found in the list of processes")?;
    } else {
        let count = cost.len() as f64;
        let cpu_mean = cost.iter().map(|(cpu, _)| cpu).sum::<f64>() / count;
        let cpu_max = cost.iter().map(|(cpu, _)| *cpu).fold(0.0, f64::max);
        let memory_mean = cost
            .iter()
            .map(|(_, memory)| mebibytes(*memory))
            .sum::<f64>()
            / count;
        let memory_max = cost.iter().map(|(_, memory)| *memory).max().unwrap_or(0);
        writeln!(
            out,
            "CPU of the whole machine: mean {cpu_mean:.3} %, max {cpu_max:.3} % over {} ticks",
            cost.len()
        )?;
        writeln!(
            out,
            "memory: mean {memory_mean:.1} MiB, max {:.1} MiB",
            mebibytes(memory_max)
        )?;
    }
    Ok(())
}
