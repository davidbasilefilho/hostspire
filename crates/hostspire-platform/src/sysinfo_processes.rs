//! The process list from `sysinfo`, for Linux only.
//!
//! This module is never compiled for Windows. There `sysinfo` opens every process with the right
//! to read its memory, and refreshing the working directory reads that memory, which a program
//! that guards itself, such as a game with anti-cheat, can take for an attack. Windows lists
//! processes in `crate::windows::processes` instead.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::Path;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use time::OffsetDateTime;

use crate::executable::is_wine_loader;
use crate::sampler::is_named;
use crate::types::ProcessInfo;

/// What is read about every process. The command line, environment and user are never
/// requested.
///
/// The threads are left out by name, because the library lists them as processes of their own unless
/// it is told not to, each with the memory of the whole process.
///
/// The executable is read again on every tick. A process seen between `fork` and `exec` still
/// has the executable of its parent, and is another program once it has executed, so an
/// executable kept from the first sight would stay wrong for as long as the process lives. A later
/// `exec` costs nothing more than this read, one `readlink` of `/proc/<pid>/exe` for each process
/// and tick.
fn everyone(with_cpu: bool) -> ProcessRefreshKind {
    let kind = ProcessRefreshKind::nothing()
        .without_tasks()
        .with_memory()
        .with_disk_usage()
        .with_exe(UpdateKind::Always);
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

/// Reads the working directory of the processes named in `wanted`, and of every Windows program
/// that runs under Wine: all of them have the same executable, so the folder they run in is the
/// only trace of which game one belongs to. No other process is asked.
///
/// It is read on every tick for those processes, because a process seen between `fork` and the
/// move to its folder would otherwise keep the folder of its parent. That is one `readlink` of
/// `/proc/<pid>/cwd` for each such process.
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
            ProcessRefreshKind::nothing()
                .without_tasks()
                .with_cwd(UpdateKind::Always),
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
    cores: usize,
    working_directory_of: &[String],
    known: &mut Known,
) -> Vec<ProcessInfo> {
    refresh(system, with_cpu);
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
        let first = list(&mut system, true, 1, &[], &mut known);
        assert_eq!(
            cpu_of(&first),
            Some(None),
            "this process is new to the first list"
        );
        let second = list(&mut system, true, 1, &[], &mut known);
        assert!(
            matches!(cpu_of(&second), Some(Some(_))),
            "and measured by the second"
        );
    }

    // Mistake caught: a program listed once more for each of its threads, so that one with thirty
    // threads takes thirty times its memory and twice its processor time.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_thread_is_not_a_process() {
        let (told, id) = std::sync::mpsc::channel();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            // `<process>/task/<thread>`
            let link = std::fs::read_link("/proc/thread-self").expect("a thread");
            let thread = link.file_name().expect("its number").to_string_lossy();
            told.send(thread.parse::<u32>().expect("a number"))
                .expect("heard");
            let _ = stopped.recv();
        });
        let id = id.recv().expect("the number of the thread");
        let mut system = System::new().expect("the system");
        // The folder of this program is asked for too, which is a second reading of it.
        let own = std::env::current_exe().expect("this program");
        let own = [executable_name(Some(&own), OsStr::new(""))];
        let listed = list(&mut system, true, 1, &own, &mut Known::new());
        drop(stop);
        thread.join().expect("no panic");
        assert!(
            listed
                .iter()
                .any(|process| process.pid == std::process::id())
        );
        assert!(listed.iter().all(|process| process.pid != id));
    }
}
