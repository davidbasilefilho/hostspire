//! The counters that explain a stutter: how long the disks take, how often the memory manager reads
//! pages from them, the time the processor spends in interrupts and deferred procedure calls, the
//! limit on its performance and the system memory the graphics adapters use.
//!
//! Each set has a query of its own, so that a counter that a machine lacks costs the other sets
//! nothing. The counters are asked for by one instance (`_Total`, or none for the memory), so
//! that a value means the same on a machine with one disk and on one with five. Rates and times
//! are formatted by the system as the type of each counter demands.

use super::ffi::Query;
use super::{Item, core_of, parse_items};
use crate::source::{Context, Source};
use crate::types::{Observation, Quantity, SourceStatus};
use crate::wincounters::{latency_ms, non_negative, percent, shared_usage};

/// Opens a query and takes the first sample, which the counters that are rates measure from.
fn open_sampled(paths: &[&str]) -> Result<Query, String> {
    Query::open(paths).and_then(|query| query.collect().map(|()| query))
}

/// The first reason among values that all failed, or `None` when any of them has a value.
fn all_failed<const N: usize>(values: &[Result<f64, String>; N]) -> Option<String> {
    if values.iter().all(Result::is_err) {
        values.iter().find_map(|value| value.clone().err())
    } else {
        None
    }
}

/// Reads every counter of an open query after a new sample.
fn sample<const N: usize>(query: &Query) -> Result<[Result<f64, String>; N], String> {
    query.collect()?;
    Ok(std::array::from_fn(|index| query.value(index)))
}

const DISK_NAME: &str = "windows.pdh.disk";
const DISK: &[Quantity] = &[
    Quantity::DiskReadLatency,
    Quantity::DiskWriteLatency,
    Quantity::DiskQueue,
];

/// How long the disks take and how many requests wait for them, over all physical disks.
///
/// The times are the mean of an operation over the tick and the queue is the mean length over it,
/// from the counters of `_Total`, which Windows computes from the sums of all disks: the latency
/// is weighted by the operations of each disk and the queue is the sum of the queues.
pub(crate) struct DiskSource {
    state: Result<Query, String>,
}

impl DiskSource {
    /// Opens the counters and takes the first sample.
    pub(crate) fn new() -> DiskSource {
        DiskSource {
            state: open_sampled(&[
                r"\PhysicalDisk(_Total)\Avg. Disk sec/Read",
                r"\PhysicalDisk(_Total)\Disk Reads/sec",
                r"\PhysicalDisk(_Total)\Avg. Disk sec/Write",
                r"\PhysicalDisk(_Total)\Disk Writes/sec",
                r"\PhysicalDisk(_Total)\Avg. Disk Queue Length",
            ]),
        }
    }
}

impl Source for DiskSource {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let query = match &self.state {
            Ok(query) => query,
            Err(reason) => return SourceStatus::unavailable(DISK_NAME, DISK, reason.clone()),
        };
        let values = match sample::<5>(query) {
            Ok(values) => values,
            Err(reason) => return SourceStatus::unavailable(DISK_NAME, DISK, reason),
        };
        if let Some(reason) = all_failed(&values) {
            return SourceStatus::unavailable(DISK_NAME, DISK, reason);
        }
        let [read_time, reads, write_time, writes, queue] = values;
        let latency = |time: &Result<f64, String>, operations: &Result<f64, String>| {
            time.as_ref()
                .ok()
                .zip(operations.as_ref().ok())
                .and_then(|(seconds, operations)| latency_ms(*seconds, *operations))
        };
        out.extend(
            latency(&read_time, &reads)
                .and_then(|ms| Observation::new(Quantity::DiskReadLatency, None, ms)),
        );
        out.extend(
            latency(&write_time, &writes)
                .and_then(|ms| Observation::new(Quantity::DiskWriteLatency, None, ms)),
        );
        out.extend(
            queue
                .ok()
                .and_then(non_negative)
                .and_then(|length| Observation::new(Quantity::DiskQueue, None, length)),
        );
        SourceStatus::working(DISK_NAME, DISK)
    }
}

const PAGE_READS_NAME: &str = "windows.pdh.page-reads";
const PAGE_READS: &[Quantity] = &[Quantity::PageReads];

/// How often the memory manager read pages from a disk, each second.
///
/// Windows counts them as `Page Reads/sec`. One read can bring in many pages and serve more than
/// one fault, and the reads of files through the cache are among them, so it does not compare with
/// the faults that Linux counts. Those come from the process list (see `windows::processes`).
pub(crate) struct PageReadSource {
    state: Result<Query, String>,
}

impl PageReadSource {
    /// Opens the counter and takes the first sample.
    pub(crate) fn new() -> PageReadSource {
        PageReadSource {
            state: open_sampled(&[r"\Memory\Page Reads/sec"]),
        }
    }
}

impl Source for PageReadSource {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let query = match &self.state {
            Ok(query) => query,
            Err(reason) => {
                return SourceStatus::unavailable(PAGE_READS_NAME, PAGE_READS, reason.clone());
            }
        };
        match sample::<1>(query) {
            Ok([Ok(rate)]) => {
                out.extend(
                    non_negative(rate)
                        .and_then(|rate| Observation::new(Quantity::PageReads, None, rate)),
                );
                SourceStatus::working(PAGE_READS_NAME, PAGE_READS)
            }
            Ok([Err(reason)]) | Err(reason) => {
                SourceStatus::unavailable(PAGE_READS_NAME, PAGE_READS, reason)
            }
        }
    }
}

const INTERRUPTS_NAME: &str = "windows.pdh.cpu-interrupts";
const INTERRUPTS: &[Quantity] = &[Quantity::CpuInterrupt, Quantity::CpuDpc];

/// The share of time the processors spend in interrupts and in deferred procedure calls, the mean
/// over all logical processors (`_Total`), as Task Manager and Performance Monitor show it.
pub(crate) struct InterruptSource {
    state: Result<Query, String>,
}

impl InterruptSource {
    /// Opens the counters and takes the first sample.
    pub(crate) fn new() -> InterruptSource {
        InterruptSource {
            state: open_sampled(&[
                r"\Processor Information(_Total)\% Interrupt Time",
                r"\Processor Information(_Total)\% DPC Time",
            ]),
        }
    }
}

impl Source for InterruptSource {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let query = match &self.state {
            Ok(query) => query,
            Err(reason) => {
                return SourceStatus::unavailable(INTERRUPTS_NAME, INTERRUPTS, reason.clone());
            }
        };
        let values = match sample::<2>(query) {
            Ok(values) => values,
            Err(reason) => return SourceStatus::unavailable(INTERRUPTS_NAME, INTERRUPTS, reason),
        };
        if let Some(reason) = all_failed(&values) {
            return SourceStatus::unavailable(INTERRUPTS_NAME, INTERRUPTS, reason);
        }
        let [interrupt, dpc] = values;
        out.extend(
            interrupt
                .ok()
                .and_then(percent)
                .and_then(|share| Observation::new(Quantity::CpuInterrupt, None, share)),
        );
        out.extend(
            dpc.ok()
                .and_then(percent)
                .and_then(|share| Observation::new(Quantity::CpuDpc, None, share)),
        );
        SourceStatus::working(INTERRUPTS_NAME, INTERRUPTS)
    }
}

const LIMIT_NAME: &str = "windows.pdh.cpu-limit";
const LIMIT: &[Quantity] = &[Quantity::CpuLimit];

/// The mean over the logical processors of how much of its full performance each may reach.
/// Instances that are not a processor (`_Total` and the totals of a group) and invalid ones are
/// left out; `None` when none is left.
pub(crate) fn performance_limit(items: &[Item]) -> Option<f64> {
    let limits: Vec<f64> = items
        .iter()
        .filter(|item| core_of(&item.name).is_some())
        .filter_map(|item| item.value.and_then(percent))
        .collect();
    (!limits.is_empty()).then(|| limits.iter().sum::<f64>() / limits.len() as f64)
}

/// The performance limit of the processor, which Windows lowers for power and heat.
pub(crate) struct LimitSource {
    state: Result<Query, String>,
}

impl LimitSource {
    /// Opens the counter and takes the first sample.
    pub(crate) fn new() -> LimitSource {
        LimitSource {
            state: open_sampled(&[r"\Processor Information(*)\% Performance Limit"]),
        }
    }
}

impl Source for LimitSource {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let query = match &self.state {
            Ok(query) => query,
            Err(reason) => return SourceStatus::unavailable(LIMIT_NAME, LIMIT, reason.clone()),
        };
        let limit = query
            .collect()
            .and_then(|()| query.read(0))
            .map(|array| performance_limit(&parse_items(&array)));
        match limit {
            Ok(Some(limit)) => {
                out.extend(Observation::new(Quantity::CpuLimit, None, limit));
                SourceStatus::working(LIMIT_NAME, LIMIT)
            }
            Ok(None) => SourceStatus::unavailable(
                LIMIT_NAME,
                LIMIT,
                "the counter reports no valid limit for a logical processor",
            ),
            Err(reason) => SourceStatus::unavailable(LIMIT_NAME, LIMIT, reason),
        }
    }
}

const SHARED_NAME: &str = "windows.pdh.gpu-shared-memory";
const SHARED: &[Quantity] = &[Quantity::GpuMemShared];

/// System memory in use by the graphics adapters, summed over all of them: the counter names an
/// adapter by an identifier that cannot be tied to one GPU label, and the total is what the
/// machine gives up to the graphics.
pub(crate) struct SharedMemorySource {
    state: Result<Query, String>,
}

impl SharedMemorySource {
    /// Opens the counter.
    pub(crate) fn new() -> SharedMemorySource {
        SharedMemorySource {
            state: Query::open(&[r"\GPU Adapter Memory(*)\Shared Usage"]),
        }
    }
}

impl Source for SharedMemorySource {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let query = match &self.state {
            Ok(query) => query,
            Err(reason) => return SourceStatus::unavailable(SHARED_NAME, SHARED, reason.clone()),
        };
        let usage = query
            .collect()
            .and_then(|()| query.read(0))
            .map(|array| shared_usage(&super::pairs(parse_items(&array))));
        match usage {
            Ok(Some(bytes)) => {
                out.extend(Observation::new(Quantity::GpuMemShared, None, bytes));
                SourceStatus::working(SHARED_NAME, SHARED)
            }
            Ok(None) => {
                SourceStatus::unavailable(SHARED_NAME, SHARED, "the counter has no adapters")
            }
            Err(reason) => SourceStatus::unavailable(SHARED_NAME, SHARED, reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, value: Option<f64>) -> Item {
        Item {
            name: name.to_owned(),
            value,
        }
    }

    // Mistake caught: the total of the instances (or of a group, or a processor with no valid
    // value) counted as a processor, which skews the mean, or the mean taken over all of them
    // when one is invalid, which turns one bad instance into no reading at all.
    #[test]
    fn the_limit_is_the_mean_over_the_logical_processors_with_a_valid_value() {
        let items = [
            item("0,0", Some(100.0)),
            item("0,1", Some(80.0)),
            item("0,2", None),
            item("0,3", Some(-3.0)),
            item("0,_Total", Some(10.0)),
            item("_Total", Some(10.0)),
        ];
        assert_eq!(performance_limit(&items), Some(90.0));
        assert_eq!(performance_limit(&items[2..]), None);
        assert_eq!(performance_limit(&[]), None);
    }

    // Mistake caught: a source in which every counter failed reported as working with nothing to
    // show, so that the person is told nothing about why the readings are missing.
    #[test]
    fn a_set_with_no_value_at_all_gives_a_reason_and_one_value_is_enough() {
        let failed: [Result<f64, String>; 2] = [Err("first".to_owned()), Err("second".to_owned())];
        assert_eq!(all_failed(&failed), Some("first".to_owned()));
        let partly: [Result<f64, String>; 2] = [Err("first".to_owned()), Ok(1.0)];
        assert_eq!(all_failed(&partly), None);
    }
}
