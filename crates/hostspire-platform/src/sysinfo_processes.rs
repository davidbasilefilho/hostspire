//! The process list from `sysinfo`, for Linux and macOS only.
//!
//! This module is never compiled for Windows. There `sysinfo` opens every process with the right
//! to read its memory, and refreshing the working directory reads that memory, which a program
//! that guards itself, such as a game with anti-cheat, can take for an attack. Windows lists
//! processes in `crate::windows::processes` instead.

use std::ffi::OsStr;
use std::path::Path;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use time::OffsetDateTime;

use crate::sampler::is_named;
use crate::types::ProcessInfo;

/// What is read about every process. The command line, environment and user are never
/// requested; the executable is read once per process and kept.
fn everyone(with_cpu: bool) -> ProcessRefreshKind {
    let kind = ProcessRefreshKind::nothing()
        .with_memory()
        .with_disk_usage()
        .with_exe(UpdateKind::OnlyIfNotSet);
    if with_cpu {
        kind.with_cpu().with_gpu_usage()
    } else {
        kind
    }
}

/// Reads the list. Called once at the start so that the first tick has a baseline.
pub(crate) fn refresh(system: &mut System, with_cpu: bool) {
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, everyone(with_cpu));
}

/// Reads the working directory, once, of the processes named in `wanted` only.
fn read_working_directories(system: &mut System, wanted: &[String]) {
    if wanted.is_empty() {
        return;
    }
    let pids: Vec<Pid> = system
        .processes()
        .iter()
        .filter(|(_, process)| {
            process.cwd().is_none()
                && is_named(wanted, &executable_name(process.exe(), process.name()))
        })
        .map(|(pid, _)| *pid)
        .collect();
    if !pids.is_empty() {
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            false,
            ProcessRefreshKind::nothing().with_cwd(UpdateKind::OnlyIfNotSet),
        );
    }
}

/// Refreshes the list and returns it. `cores` is the number of logical cores, the denominator of
/// the CPU share of a process, and `working_directory_of` names the programs whose working
/// directory is read.
pub(crate) fn list(
    system: &mut System,
    with_cpu: bool,
    cores: usize,
    working_directory_of: &[String],
) -> Vec<ProcessInfo> {
    refresh(system, with_cpu);
    read_working_directories(system, working_directory_of);
    let cores = cores.max(1) as f64;
    system
        .processes()
        .iter()
        .filter(|(pid, _)| pid.as_u32() != 0)
        .map(|(pid, process)| {
            let usage = process.disk_usage();
            ProcessInfo {
                pid: pid.as_u32(),
                parent: process.parent().map(|parent| parent.as_u32()),
                name: executable_name(process.exe(), process.name()),
                exe: process.exe().map(Path::to_path_buf),
                cwd: process.cwd().map(Path::to_path_buf),
                // Zero is what the library reports when it cannot read the start time.
                started_at: Some(process.start_time())
                    .filter(|seconds| *seconds > 0)
                    .and_then(|seconds| i64::try_from(seconds).ok())
                    .and_then(|seconds| OffsetDateTime::from_unix_timestamp(seconds).ok()),
                // Per core in the library; hostspire reports the share of the whole machine.
                cpu_percent: with_cpu
                    .then(|| (f64::from(process.cpu_usage()) / cores).clamp(0.0, 100.0)),
                memory_bytes: process.memory(),
                gpu_percent: if with_cpu {
                    process
                        .gpu_usage()
                        .map(|usage| f64::from(usage).clamp(0.0, 100.0))
                } else {
                    None
                },
                // Zero totals are what the library reports for a process it cannot read.
                disk_read_bytes: Some(usage.total_read_bytes).filter(|bytes| *bytes > 0),
                disk_written_bytes: Some(usage.total_written_bytes).filter(|bytes| *bytes > 0),
            }
        })
        .collect()
}

/// The file name of an executable, falling back to the name the system gives the process (which
/// some systems truncate).
fn executable_name(exe: Option<&Path>, name: &OsStr) -> String {
    exe.and_then(Path::file_name)
        .unwrap_or(name)
        .to_string_lossy()
        .into_owned()
}
