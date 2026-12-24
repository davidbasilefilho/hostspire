//! The process list of Windows.
//!
//! Hostspire never opens another process for more than its image path, because a program that
//! guards its memory, such as a game with anti-cheat, can take any other access to it as an
//! attack. So:
//!
//! * pid, parent, start time, CPU time, memory and disk totals of every process come from one
//!   system-wide query that opens no process (`crate::winproc` parses it);
//! * the image path is read once per process with `PROCESS_QUERY_LIMITED_INFORMATION`; a refusal
//!   is tried again on the next ticks, up to three attempts in all, because a process that has
//!   just started can refuse for a moment, and is then remembered (`crate::winproc::PathCache`);
//! * GPU use comes from the performance counters, which read no process;
//! * the working directory is not read at all, because Windows gives it only by reading the
//!   memory of the process. It is `None`.

mod ffi;

use std::collections::HashMap;
use std::time::Instant;

use ffi::ProcessQuery;

use super::counters::ProcessGpu;
use crate::types::{Observation, ProcessDetails, ProcessInfo, Quantity, SourceStatus};
use crate::winproc::{
    CpuTracker, PathCache, RawProcess, file_time_to_date, now_as_file_time, recognises_layout,
};

const PROCESSES: &str = "processes";
const PROCESS_GPU: &str = "processes.gpu";
const GPU_ENGINE: &str = "windows.pdh.gpu-engine";
const GPU_ENGINE_PROVIDES: &[Quantity] = &[Quantity::GpuEngineUtil];

/// Lists the processes, tick after tick.
pub(crate) struct Processes {
    query: Result<ProcessQuery, String>,
    gpu: ProcessGpu,
    tracker: CpuTracker,
    last: Option<Instant>,
    /// Image paths by process id and creation time. A process the system refuses to describe is
    /// asked about a few times and then left without one.
    paths: PathCache,
    layout_known: bool,
}

impl Processes {
    /// Loads the query and opens the counters. A failure is reported by the first list.
    pub(crate) fn new() -> Processes {
        Processes {
            query: ProcessQuery::open(),
            gpu: ProcessGpu::new(),
            tracker: CpuTracker::default(),
            last: None,
            paths: PathCache::default(),
            layout_known: false,
        }
    }

    /// Every process with the readings that were taken now, and the state of the sources that
    /// provided them. `cores` is the number of logical cores. The GPU engine counters that give
    /// the use of each process give that of each type of engine too, which is added to `out`.
    pub(crate) fn list(
        &mut self,
        cores: usize,
        out: &mut Vec<Observation>,
    ) -> (Vec<ProcessInfo>, Vec<SourceStatus>) {
        let mut sources = Vec::new();
        let gpu = self.read_gpu(out, &mut sources);
        let raw = match self.read() {
            Ok(raw) => raw,
            Err(reason) => {
                sources.push(SourceStatus::unavailable(PROCESSES, &[], reason));
                return (Vec::new(), sources);
            }
        };
        sources.push(SourceStatus::working(PROCESSES, &[]));

        let now = Instant::now();
        let elapsed = self.last.map(|last| now.duration_since(last));
        self.last = Some(now);
        let cpu = self.tracker.update(&raw, elapsed, cores);

        let live: Vec<(u32, u64)> = raw
            .iter()
            .filter(|process| process.pid != 0)
            .map(|process| (process.pid, process.created))
            .collect();
        self.paths.refresh(&live, ffi::image_path);

        let processes = raw
            .into_iter()
            .filter(|process| process.pid != 0)
            .map(|process| {
                let exe = self.paths.get((process.pid, process.created));
                ProcessInfo {
                    pid: process.pid,
                    parent: (process.parent != 0).then_some(process.parent),
                    name: name_of(&process, exe.as_deref()),
                    exe,
                    cwd: None,
                    started_at: file_time_to_date(process.created),
                    cpu_percent: cpu.get(&process.pid).copied(),
                    memory_bytes: process.working_set,
                    gpu_percent: gpu.get(&process.pid).copied(),
                    disk_read_bytes: Some(process.read_bytes),
                    disk_written_bytes: Some(process.write_bytes),
                    details: ProcessDetails::default(),
                }
            })
            .collect();
        (processes, sources)
    }

    /// The GPU use of each process by process id. The use of each engine type goes to `out`, and
    /// the state of both counters' sources to `sources`, whether they work or not.
    fn read_gpu(
        &mut self,
        out: &mut Vec<Observation>,
        sources: &mut Vec<SourceStatus>,
    ) -> HashMap<u32, f64> {
        match self.gpu.read() {
            Ok(usage) => {
                sources.push(SourceStatus::working(PROCESS_GPU, &[]));
                sources.push(SourceStatus::working(GPU_ENGINE, GPU_ENGINE_PROVIDES));
                out.extend(usage.by_engine.into_iter().filter_map(|(engine, percent)| {
                    Observation::new(Quantity::GpuEngineUtil, Some(engine), percent)
                }));
                usage.by_process
            }
            Err(reason) => {
                sources.push(SourceStatus::unavailable(PROCESS_GPU, &[], reason.clone()));
                sources.push(SourceStatus::unavailable(
                    GPU_ENGINE,
                    GPU_ENGINE_PROVIDES,
                    reason,
                ));
                HashMap::new()
            }
        }
    }

    /// The raw list, checked once against the process that asks.
    fn read(&mut self) -> Result<Vec<RawProcess>, String> {
        let query = self.query.as_mut().map_err(|reason| reason.clone())?;
        let raw = query.snapshot()?;
        if !self.layout_known {
            let own_name = std::env::current_exe()
                .ok()
                .and_then(|path| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .unwrap_or_default();
            if !recognises_layout(&raw, std::process::id(), &own_name, now_as_file_time()) {
                return Err(
                    "this version of Windows lists processes in a layout hostspire does not know"
                        .to_owned(),
                );
            }
            self.layout_known = true;
        }
        Ok(raw)
    }
}

/// The image name of the system, or the file name of the path when the system left it empty.
fn name_of(process: &RawProcess, exe: Option<&std::path::Path>) -> String {
    if process.name.is_empty() {
        exe.and_then(std::path::Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        process.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: the layout offsets differ from what Windows really returns, so that the
    // parent, creation time, CPU time or I/O of a process are read from the wrong bytes. A child
    // that this test starts is the one process whose parent and start are known in advance.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_system_list_matches_a_child_this_test_starts() {
        let before = now_as_file_time();
        let mut child = std::process::Command::new(
            std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()),
        )
        .args(["/c", "ping", "-n", "4", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("a child");
        let mut processes = Processes::new();
        let (first, sources) = processes.list(4, &mut Vec::new());
        let (second, _) = processes.list(4, &mut Vec::new());
        let own = std::process::id();
        let found = second
            .iter()
            .find(|process| process.pid == child.id())
            .expect("the child is listed");
        let _ = child.kill();
        let _ = child.wait();
        let list_source = sources.iter().find(|source| source.name == PROCESSES);
        assert_eq!(
            list_source.map(|source| source.state.clone()),
            Some(crate::SourceState::Working)
        );
        assert_eq!(found.parent, Some(own));
        let started = found.started_at.expect("a start time");
        let started_ticks =
            u64::try_from((started.unix_timestamp_nanos() / 100) + 116_444_736_000_000_000_i128)
                .expect("a file time");
        assert!(
            started_ticks + 5 * 10_000_000 >= before
                && started_ticks <= now_as_file_time() + 5 * 10_000_000,
            "the start time is within seconds of when the child was started"
        );
        assert!(found.memory_bytes > 0 && found.disk_read_bytes.is_some());
        assert!(
            found.cwd.is_none(),
            "the working directory is never read on Windows"
        );
        assert!(
            found.exe.is_some(),
            "the image path of a process of the same user is readable"
        );
        // Our own process has used CPU between the two lists, and the first list has no rates.
        assert!(first.iter().all(|process| process.cpu_percent.is_none()));
        assert!(second.iter().any(|process| process.cpu_percent.is_some()));
    }
}
