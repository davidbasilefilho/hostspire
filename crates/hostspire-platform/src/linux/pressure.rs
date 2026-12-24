//! The time programs spend waiting, from the pressure files of the kernel (`/proc/pressure`).
//!
//! The kernel adds up, in microseconds since boot, the time in which at least one program that had
//! work waited for the processor, a disk or memory (`some`), and the time in which all of them did
//! (`full`). Only the growth of those counts is used, not the averages beside them, so a wait of a
//! few milliseconds between two ticks is in the reading of its tick.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::source::{Context, Source};
use crate::types::{Observation, Quantity, SourceStatus};

/// The microseconds since boot in which some program, and every program, waited for one resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Waited {
    some: u64,
    /// Absent for the processor in old kernels, which could not say it.
    full: Option<u64>,
}

/// The counts of one pressure file. `None` when it has no `some` line.
pub(crate) fn parse_pressure(text: &str) -> Option<Waited> {
    let total = |kind: &str| {
        text.lines().find_map(|line| {
            let mut fields = line.split_whitespace();
            if fields.next() != Some(kind) {
                return None;
            }
            fields
                .find_map(|field| field.strip_prefix("total="))?
                .parse()
                .ok()
        })
    };
    Some(Waited {
        some: total("some")?,
        full: total("full"),
    })
}

/// The share of `microseconds` that a count grew by, in percent. `None` when no time passed or the
/// count went down. The kernel brings a count up to date a little before or after the clock is
/// read, so a wait of the whole time can come out just above it.
pub(crate) fn share(before: u64, now: u64, microseconds: f64) -> Option<f64> {
    let grown = now.checked_sub(before)?;
    (microseconds > 0.0).then(|| (grown as f64 * 100.0 / microseconds).min(100.0))
}

const STALLS: &[Quantity] = &[
    Quantity::CpuStall,
    Quantity::DiskStall,
    Quantity::DiskStallFull,
    Quantity::MemStall,
    Quantity::MemStallFull,
];

/// The files, with the quantities of their two lines. All programs of a machine cannot wait for
/// the processor at once, because one of them has it, so the kernel gives no such time.
const FILES: [(&str, Quantity, Option<Quantity>); 3] = [
    ("cpu", Quantity::CpuStall, None),
    ("io", Quantity::DiskStall, Some(Quantity::DiskStallFull)),
    ("memory", Quantity::MemStall, Some(Quantity::MemStallFull)),
];

type Reading = [Option<Waited>; FILES.len()];

fn read_all(root: &Path) -> Reading {
    FILES.map(|(name, ..)| {
        fs::read_to_string(root.join("proc/pressure").join(name))
            .ok()
            .and_then(|text| parse_pressure(&text))
    })
}

/// The time that programs waited, from `/proc/pressure`.
pub(crate) struct Pressure {
    root: PathBuf,
    last: Option<(Instant, Reading)>,
}

impl Pressure {
    pub(crate) fn new(root: PathBuf) -> Pressure {
        Pressure { root, last: None }
    }
}

impl Source for Pressure {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        const NAME: &str = "linux.pressure";
        let reading = read_all(&self.root);
        if reading.iter().all(Option::is_none) {
            self.last = None;
            return SourceStatus::unavailable(
                NAME,
                STALLS,
                "the kernel does not count the time that programs wait: it was built without it, or it is off (the boot option psi=1 turns it on)",
            );
        }
        let now = Instant::now();
        if let Some((then, earlier)) = &self.last {
            let microseconds = now.duration_since(*then).as_secs_f64() * 1_000_000.0;
            for ((_, some, full), (before, now)) in
                FILES.into_iter().zip(earlier.iter().zip(&reading))
            {
                let (Some(before), Some(now)) = (before, now) else {
                    continue;
                };
                out.extend(
                    share(before.some, now.some, microseconds)
                        .and_then(|percent| Observation::new(some, None, percent)),
                );
                if let (Some(quantity), Some(before), Some(now)) = (full, before.full, now.full) {
                    out.extend(
                        share(before, now, microseconds)
                            .and_then(|percent| Observation::new(quantity, None, percent)),
                    );
                }
            }
        }
        self.last = Some((now, reading));
        SourceStatus::working(NAME, STALLS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: the average of the last ten seconds (`avg10`), which reaches the reading late
    // and smooths a short wait away, taken for the count; or the two lines taken for one another.
    #[test]
    fn the_counts_are_the_totals_of_the_lines_named_some_and_full() {
        let text = "\
some avg10=3.70 avg60=1.20 avg300=0.30 total=33535078
full avg10=1.10 avg60=0.40 avg300=0.10 total=11438126
";
        assert_eq!(
            parse_pressure(text),
            Some(Waited {
                some: 33_535_078,
                full: Some(11_438_126)
            })
        );
        let old_cpu = parse_pressure("some avg10=0.00 avg60=0.00 avg300=0.00 total=7\n");
        assert_eq!(old_cpu.map(|waited| waited.full), Some(None));
        assert_eq!(parse_pressure("full total=1\n"), None);
    }

    // Mistake caught: microseconds divided by milliseconds or seconds, which gives a plausible share
    // that is a thousand times wrong, and a count that went down read as an enormous wait.
    #[test]
    fn a_stall_of_75_ms_in_two_seconds_is_three_and_three_quarters_percent() {
        assert_eq!(share(1_000, 76_000, 2_000_000.0), Some(3.75));
        assert_eq!(share(0, 2_000_100, 2_000_000.0), Some(100.0));
        assert_eq!(share(5, 4, 2_000_000.0), None);
        assert_eq!(share(5, 5, 0.0), None);
    }

    // Mistake caught: the waits of memory reported as those of the disk, the time since boot
    // reported by the first tick, or a kernel without the files read as one where nothing waits.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn each_file_gives_its_own_quantities_from_the_second_tick_on() {
        let dir = tempfile::tempdir().expect("temp dir");
        let folder = dir.path().join("proc/pressure");
        let mut source = Pressure::new(dir.path().to_owned());
        let mut context = Context::default();
        let mut out = Vec::new();
        let status = source.read(&mut context, &mut out);
        assert!(matches!(
            status.state,
            crate::types::SourceState::Unavailable { .. }
        ));

        fs::create_dir_all(&folder).expect("create folders");
        let write = |name: &str, some: u64, full: u64| {
            fs::write(
                folder.join(name),
                format!("some avg10=0.00 total={some}\nfull avg10=0.00 total={full}\n"),
            )
            .expect("write fixture");
        };
        for name in ["cpu", "io", "memory"] {
            write(name, 10_000_000, 5_000_000);
        }
        source.read(&mut context, &mut out);
        assert!(out.is_empty(), "nothing to measure from yet");
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Only the disk made programs wait, and never all of them.
        write("io", 10_001_000, 5_000_000);
        source.read(&mut context, &mut out);
        let value = |quantity: Quantity| {
            out.iter()
                .find(|reading| reading.quantity == quantity)
                .map(|reading| reading.value)
        };
        assert!(value(Quantity::DiskStall).is_some_and(|percent| percent > 0.0));
        assert_eq!(value(Quantity::DiskStallFull), Some(0.0));
        assert_eq!(value(Quantity::CpuStall), Some(0.0));
        assert_eq!(value(Quantity::MemStall), Some(0.0));
        assert_eq!(out.len(), STALLS.len());
    }
}
