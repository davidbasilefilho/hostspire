//! The process list from `sysinfo`, for Linux and macOS only.
//!
//! This module is never compiled for Windows. There `sysinfo` opens every process with the right
//! to read its memory, and refreshing the working directory reads that memory, which a program
//! that guards itself, such as a game with anti-cheat, can take for an attack. Windows lists
//! processes in `crate::windows::processes` instead.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use time::OffsetDateTime;

use crate::executable::is_wine_loader;
use crate::sampler::is_named;
use crate::types::{ProcessDetails, ProcessInfo};

/// How often the graphics use of the processes is read on macOS. The system has no list of it: the
/// library walks the whole registry of devices, which was most of what the service cost there when
/// it did so on every tick. A process keeps its last reading in between, which is its mean over the
/// time between two walks.
pub(crate) const GPU_INTERVAL: Duration = Duration::from_secs(10);

/// What is read about every process. The command line, environment and user are never
/// requested.
///
/// The executable is read again on every tick. A process seen between `fork` and `exec` still
/// has the executable of its parent, and is another program once it has executed (launchd
/// starts `xpcproxy`, which then becomes the service), so an executable kept from the first
/// sight would stay wrong for as long as the process lives. A later `exec` costs nothing more
/// than this read: on Linux one `readlink` of `/proc/<pid>/exe` for each process and tick, on
/// macOS nothing for a process whose arguments the library reads anyway (the path comes with
/// them) and one `proc_pidpath` for each process whose arguments it may not read.
///
/// `with_gpu` asks for the graphics use too; see [`GPU_INTERVAL`]. On Linux it is never asked for:
/// the library counts a device that a child inherited once for every process, so there the module of
/// the system reads it.
fn everyone(with_cpu: bool, with_gpu: bool) -> ProcessRefreshKind {
    let kind = ProcessRefreshKind::nothing()
        .with_memory()
        .with_disk_usage()
        .with_exe(UpdateKind::Always);
    let kind = if with_cpu { kind.with_cpu() } else { kind };
    if with_gpu && cfg!(target_os = "macos") {
        kind.with_gpu_usage()
    } else {
        kind
    }
}

/// Reads the list. Called once at the start so that the first tick has a baseline.
pub(crate) fn refresh(system: &mut System, with_cpu: bool, with_gpu: bool) {
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, everyone(with_cpu, with_gpu));
}

/// Reads the working directory of the processes named in `wanted`, and of every Windows program
/// that runs under Wine: all of them have the same executable, so the folder they run in is the
/// only trace of which game one belongs to. No other process is asked.
///
/// It is read on every tick for those processes, because a process seen between `fork` and the
/// move to its folder would otherwise keep the folder of its parent. That is one `readlink` of
/// `/proc/<pid>/cwd` (Linux) or one `proc_pidinfo` (macOS) for each such process.
fn read_working_directories(system: &mut System, wanted: &[String]) {
    let pids: Vec<Pid> = system
        .processes()
        .iter()
        .filter(|(_, process)| {
            is_wine_loader_path(process.exe())
                || is_named(wanted, &executable_name(process.exe(), process.name()))
        })
        .map(|(pid, _)| *pid)
        .collect();
    if !pids.is_empty() {
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            false,
            ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
        );
    }
}

fn is_wine_loader_path(exe: Option<&Path>) -> bool {
    exe.and_then(Path::file_name)
        .is_some_and(|file| is_wine_loader(&file.to_string_lossy()))
}

/// The processes a list has seen, by id and start time (which tells a process from the next one
/// that takes its id).
pub(crate) type Known = HashSet<(u32, u64)>;

/// The processes of `system` as they are now.
pub(crate) fn remember(system: &System) -> Known {
    system
        .processes()
        .iter()
        .map(|(pid, process)| (pid.as_u32(), process.start_time()))
        .collect()
}

/// Refreshes the list and returns it. `cores` is the number of logical cores, the denominator of
/// the CPU share of a process, and `working_directory_of` names the programs whose working
/// directory is read. `known` holds the processes the last list had and is replaced by this
/// list's: a process that is new has no earlier reading to measure its use against, so it has
/// none, as on Windows, instead of the zero the library gives it.
pub(crate) fn list(
    system: &mut System,
    with_cpu: bool,
    with_gpu: bool,
    cores: usize,
    working_directory_of: &[String],
    known: &mut Known,
) -> Vec<ProcessInfo> {
    refresh(system, with_cpu, with_gpu);
    read_working_directories(system, working_directory_of);
    let earlier = std::mem::replace(known, remember(system));
    let cores = cores.max(1) as f64;
    system
        .processes()
        .iter()
        .filter(|(pid, _)| pid.as_u32() != 0)
        .map(|(pid, process)| {
            let usage = process.disk_usage();
            let measured = with_cpu && earlier.contains(&(pid.as_u32(), process.start_time()));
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
                cpu_percent: measured
                    .then(|| (f64::from(process.cpu_usage()) / cores).clamp(0.0, 100.0)),
                memory_bytes: process.memory(),
                gpu_percent: if measured {
                    process
                        .gpu_usage()
                        .map(|usage| f64::from(usage).clamp(0.0, 100.0))
                } else {
                    None
                },
                // Zero totals are what the library reports for a process it cannot read.
                disk_read_bytes: Some(usage.total_read_bytes).filter(|bytes| *bytes > 0),
                disk_written_bytes: Some(usage.total_written_bytes).filter(|bytes| *bytes > 0),
                details: ProcessDetails::default(),
            }
        })
        .collect()
}

/// The file name of an executable, falling back to the name the system gives the process (which
/// some systems truncate). A Windows program that runs under Wine is named as the system names
/// the process, which is the program's own name: the executable is the loader of Wine, the same
/// file for every program, so its name would hide which program it is.
fn executable_name(exe: Option<&Path>, name: &OsStr) -> String {
    let file = exe.and_then(Path::file_name);
    match file {
        Some(file) if is_wine_loader(&file.to_string_lossy()) && !name.is_empty() => {
            name.to_string_lossy().into_owned()
        }
        _ => file.unwrap_or(name).to_string_lossy().into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: every Windows game under Wine or Proton named after the loader they all
    // run under, which makes them one program named after the compatibility tool.
    #[test]
    fn a_windows_program_under_wine_is_named_after_the_program_and_others_after_the_executable() {
        let loader = Path::new("/library/steamapps/common/Proton 9.0/files/bin/wine64-preloader");
        assert_eq!(
            executable_name(Some(loader), OsStr::new("Game.exe")),
            "Game.exe"
        );
        assert_eq!(
            executable_name(Some(loader), OsStr::new("")),
            "wine64-preloader",
            "a process without a name keeps the loader's"
        );
        assert_eq!(
            executable_name(
                Some(Path::new("/usr/bin/gnome-system-monitor")),
                OsStr::new("gnome-system-mo")
            ),
            "gnome-system-monitor",
            "the system truncates names; the executable is the full one"
        );
        assert_eq!(executable_name(None, OsStr::new("kthreadd")), "kthreadd");
    }

    // Mistake caught: a process that was not there at the last list reading as using no CPU
    // (zero, which the library gives it) where Windows says nothing, so that the first reading
    // of every new process was a measured idle.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_process_that_is_new_has_no_cpu_reading_until_the_next_list() {
        let mut system = System::new().expect("the system can be queried");
        let own = std::process::id();
        let cpu_of = |processes: &[ProcessInfo]| {
            processes
                .iter()
                .find(|process| process.pid == own)
                .map(|process| process.cpu_percent)
        };
        let mut known = Known::new();
        let first = list(&mut system, true, true, 1, &[], &mut known);
        assert_eq!(
            cpu_of(&first),
            Some(None),
            "this process is new to the first list"
        );
        let second = list(&mut system, true, true, 1, &[], &mut known);
        assert!(
            matches!(cpu_of(&second), Some(Some(_))),
            "and measured by the second"
        );
    }
}
