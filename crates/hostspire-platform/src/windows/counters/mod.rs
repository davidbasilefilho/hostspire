//! Readings from the performance counters: the CPU clocks, the page file, the memory of the
//! graphics adapters, the power of the processor and the use of the graphics engines. The
//! counters that explain a stutter are in [`stall`].
//!
//! Windows reports a fixed base frequency to programs that ask the power manager; the actual
//! clock is that base times the `% Processor Performance` counter, as Task Manager shows it.

mod ffi;
mod stall;

use std::collections::{BTreeSet, HashMap};

use ffi::{Query, RawArray};

pub(crate) use stall::{
    DiskSource, InterruptSource, LimitSource, PageReadSource, SharedMemorySource,
};

use crate::source::{Context, Source};
use crate::types::{Observation, Quantity, SourceStatus};
use crate::wincounters::gpu_by_engine;

const NAME: &str = "windows.pdh.cpu-clock";
const PROVIDES: &[Quantity] = &[Quantity::CpuClock, Quantity::CpuCoreClock];

/// Bytes in one `PDH_FMT_COUNTERVALUE_ITEM_W`: a name pointer, a status and a double.
const ITEM_SIZE: usize = 24;
const STATUS_OFFSET: usize = 8;
const VALUE_OFFSET: usize = 16;
const MAX_ITEMS: usize = 16_384;
const MAX_NAME_UNITS: usize = 256;

/// One instance of a counter.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Item {
    /// The instance name, such as `0,3` for processor 3 of group 0.
    pub name: String,
    /// The value, only when the system marks it as valid.
    pub value: Option<f64>,
}

/// Reads the items of a counter array. The array is untrusted: counts, offsets and pointers are
/// checked against the buffer, and an item that does not fit is skipped.
pub(crate) fn parse_items(array: &RawArray) -> Vec<Item> {
    parse_array(&array.bytes, array.base, array.count)
}

/// The instances as name and value, which is what the arithmetic that every system tests takes.
fn pairs(items: Vec<Item>) -> Vec<(String, Option<f64>)> {
    items
        .into_iter()
        .map(|item| (item.name, item.value))
        .collect()
}

fn parse_array(bytes: &[u8], base: usize, count: usize) -> Vec<Item> {
    let mut items = Vec::new();
    for position in 0..count.min(MAX_ITEMS) {
        let Some(start) = position.checked_mul(ITEM_SIZE) else {
            break;
        };
        let Some(item) = start
            .checked_add(ITEM_SIZE)
            .and_then(|end| bytes.get(start..end))
        else {
            break;
        };
        let pointer = usize::from_ne_bytes(match item[..size_of::<usize>()].try_into() {
            Ok(pointer) => pointer,
            Err(_) => break,
        });
        let status = u32::from_ne_bytes(
            item[STATUS_OFFSET..STATUS_OFFSET + 4]
                .try_into()
                .unwrap_or_default(),
        );
        let value = f64::from_ne_bytes(
            item[VALUE_OFFSET..VALUE_OFFSET + 8]
                .try_into()
                .unwrap_or_default(),
        );
        let Some(name) = read_name(bytes, base, pointer) else {
            continue;
        };
        // Statuses 0 (valid) and 1 (new data) carry a value; everything else is an error code.
        let valid = status <= 1 && value.is_finite();
        items.push(Item {
            name,
            value: valid.then_some(value),
        });
    }
    items
}

/// The UTF-16 string at `pointer`, which must lie inside the buffer that starts at `base`.
fn read_name(bytes: &[u8], base: usize, pointer: usize) -> Option<String> {
    let offset = pointer.checked_sub(base)?;
    let rest = bytes.get(offset..)?;
    let mut units = Vec::new();
    for pair in rest.as_chunks::<2>().0.iter().take(MAX_NAME_UNITS) {
        let unit = u16::from_ne_bytes([pair[0], pair[1]]);
        if unit == 0 {
            return Some(String::from_utf16_lossy(&units));
        }
        units.push(unit);
    }
    None
}

/// The core number of a `group,index` instance name; `_Total` and other names yield `None`.
fn core_of(name: &str) -> Option<(u32, u32)> {
    let (group, index) = name.split_once(',')?;
    Some((group.parse().ok()?, index.parse().ok()?))
}

/// Combines the two counters into one clock per logical core, in megahertz, each with the number
/// of its core. A core whose counters are invalid leaves a gap in the numbers, so that the cores
/// after it keep their own and the clock of one is never labelled as that of another.
pub(crate) fn clocks(performance: &[Item], frequency: &[Item]) -> Vec<(usize, f64)> {
    let mut cores: Vec<((u32, u32), Option<f64>)> = Vec::new();
    for item in performance {
        let Some(core) = core_of(&item.name) else {
            continue;
        };
        let base = frequency
            .iter()
            .find(|candidate| candidate.name == item.name)
            .and_then(|candidate| candidate.value)
            .filter(|base| *base > 0.0);
        let clock = item
            .value
            .zip(base)
            .map(|(percent, base)| base * percent / 100.0)
            // Anything beyond what a CPU can run at is a counter glitch, not a reading.
            .filter(|clock| clock.is_finite() && (0.0..=10_000.0).contains(clock));
        cores.push((core, clock));
    }
    cores.sort_by_key(|(core, _)| *core);
    cores
        .into_iter()
        .enumerate()
        .filter_map(|(number, (_, clock))| Some((number, clock?)))
        .collect()
}

/// CPU clocks from the performance counters.
pub(crate) struct ClockSource {
    state: Result<Query, String>,
}

impl ClockSource {
    /// Opens the counters and takes the first sample, which rate counters need as a baseline.
    pub(crate) fn new() -> ClockSource {
        let state = Query::open(&[
            r"\Processor Information(*)\% Processor Performance",
            r"\Processor Information(*)\Processor Frequency",
        ])
        .and_then(|query| query.collect().map(|()| query));
        ClockSource { state }
    }
}

impl Source for ClockSource {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let query = match &self.state {
            Ok(query) => query,
            Err(reason) => return SourceStatus::unavailable(NAME, PROVIDES, reason.clone()),
        };
        let result = query.collect().and_then(|()| {
            let performance = parse_items(&query.read(0)?);
            let frequency = parse_items(&query.read(1)?);
            Ok(clocks(&performance, &frequency))
        });
        match result {
            Ok(clocks) => {
                for (core, clock) in &clocks {
                    out.extend(Observation::new(
                        Quantity::CpuCoreClock,
                        Some(core.to_string()),
                        *clock,
                    ));
                }
                if !clocks.is_empty() {
                    let sum: f64 = clocks.iter().map(|(_, clock)| clock).sum();
                    out.extend(Observation::new(
                        Quantity::CpuClock,
                        None,
                        sum / clocks.len() as f64,
                    ));
                }
                SourceStatus::working(NAME, PROVIDES)
            }
            Err(reason) => SourceStatus::unavailable(NAME, PROVIDES, reason),
        }
    }
}

const PAGE_FILE_NAME: &str = "windows.pdh.page-file";
const PAGE_FILE: &[Quantity] = &[Quantity::SwapUsed];

/// Page file use. The library behind the portable sampler approximates it with the commit
/// charge, which reads zero while the page file is in use, so Windows reads the real counter.
pub(crate) struct PageFileSource {
    state: Result<Query, String>,
}

impl PageFileSource {
    /// Opens the counter.
    pub(crate) fn new() -> PageFileSource {
        PageFileSource {
            state: Query::open(&[r"\Paging File(*)\% Usage"]),
        }
    }
}

/// The percentage the `_Total` instance reports, when it is valid.
pub(crate) fn page_file_percent(items: &[Item]) -> Option<f64> {
    items
        .iter()
        .find(|item| item.name == "_Total")
        .and_then(|item| item.value)
        .filter(|percent| (0.0..=100.0).contains(percent))
}

impl Source for PageFileSource {
    fn read(&mut self, context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let query = match &self.state {
            Ok(query) => query,
            Err(reason) => {
                return SourceStatus::unavailable(PAGE_FILE_NAME, PAGE_FILE, reason.clone());
            }
        };
        let percent = query
            .collect()
            .and_then(|()| query.read(0))
            .map(|array| page_file_percent(&parse_items(&array)));
        match percent {
            Ok(Some(percent)) if context.swap_total_bytes > 0 => {
                out.extend(Observation::new(
                    Quantity::SwapUsed,
                    None,
                    percent / 100.0 * context.swap_total_bytes as f64,
                ));
                SourceStatus::working(PAGE_FILE_NAME, PAGE_FILE)
            }
            Ok(Some(_)) => {
                SourceStatus::unavailable(PAGE_FILE_NAME, PAGE_FILE, "no page file is configured")
            }
            // The counter answered with nothing usable, which says nothing about the page file.
            Ok(None) => SourceStatus::unavailable(
                PAGE_FILE_NAME,
                PAGE_FILE,
                "the counter reports no valid page file usage",
            ),
            Err(reason) => SourceStatus::unavailable(PAGE_FILE_NAME, PAGE_FILE, reason),
        }
    }
}

const GPU_MEMORY_NAME: &str = "windows.pdh.gpu-memory";
const GPU_MEMORY: &[Quantity] = &[Quantity::GpuMemUsed];

/// Dedicated GPU memory in use across the whole adapter.
///
/// The counter names adapters by an identifier that cannot be tied to a PCI address without
/// calling the graphics kernel, so it is attributed only on a machine with a single GPU, where
/// the software renderer is the only other instance and uses no dedicated memory. A vendor
/// source that already reported the memory wins.
pub(crate) struct GpuMemorySource {
    state: Result<Query, String>,
}

impl GpuMemorySource {
    /// Opens the counter.
    pub(crate) fn new() -> GpuMemorySource {
        GpuMemorySource {
            state: Query::open(&[r"\GPU Adapter Memory(*)\Dedicated Usage"]),
        }
    }
}

/// The largest dedicated usage among the adapters.
pub(crate) fn largest_dedicated_usage(items: &[Item]) -> Option<f64> {
    items
        .iter()
        .filter_map(|item| item.value)
        .filter(|bytes| *bytes >= 0.0)
        .reduce(f64::max)
}

impl Source for GpuMemorySource {
    fn read(&mut self, context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let query = match &self.state {
            Ok(query) => query,
            Err(reason) => {
                return SourceStatus::unavailable(GPU_MEMORY_NAME, GPU_MEMORY, reason.clone());
            }
        };
        let Some(label) = context.gpus.only() else {
            return SourceStatus::unavailable(
                GPU_MEMORY_NAME,
                GPU_MEMORY,
                "with several GPUs the adapter counters cannot be tied to one of them",
            );
        };
        let usage = query
            .collect()
            .and_then(|()| query.read(0))
            .map(|array| largest_dedicated_usage(&parse_items(&array)));
        match usage {
            Ok(Some(bytes)) => {
                let reported = out.iter().any(|observation| {
                    observation.quantity == Quantity::GpuMemUsed
                        && observation.label.as_deref() == Some(label.as_str())
                });
                if !reported {
                    out.extend(Observation::new(Quantity::GpuMemUsed, Some(label), bytes));
                }
                SourceStatus::working(GPU_MEMORY_NAME, GPU_MEMORY)
            }
            Ok(None) => SourceStatus::unavailable(
                GPU_MEMORY_NAME,
                GPU_MEMORY,
                "the counter has no adapters",
            ),
            Err(reason) => SourceStatus::unavailable(GPU_MEMORY_NAME, GPU_MEMORY, reason),
        }
    }
}

const CPU_POWER_NAME: &str = "windows.pdh.cpu-power";
const CPU_POWER: &[Quantity] = &[Quantity::CpuPower];

/// More than any processor package draws, in milliwatts; a larger value is a counter glitch.
const MAX_PACKAGE_MILLIWATTS: f64 = 1_000_000.0;

/// Processor package power from the Energy Meter counters, which Windows fills from the
/// processor's own energy registers on machines that expose them.
pub(crate) struct CpuPowerSource {
    state: Result<Query, String>,
}

impl CpuPowerSource {
    /// Opens the counter and takes the baseline that the power is measured from.
    pub(crate) fn new() -> CpuPowerSource {
        CpuPowerSource {
            state: Query::open(&[r"\Energy Meter(*)\Power"])
                .and_then(|query| query.collect().map(|()| query)),
        }
    }
}

/// Whether the instance is the whole of a processor package, such as `RAPL_Package0_PKG`; the
/// instances of single cores, the memory and `_Total` are parts of it or other sums.
fn is_package(name: &str) -> bool {
    name.to_ascii_uppercase()
        .strip_prefix("RAPL_PACKAGE")
        .and_then(|rest| rest.strip_suffix("_PKG"))
        .is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// The power of all processor packages together, in watts, from the milliwatts of the `Power`
/// counter. All packages must report a plausible value: a sum without one would be too low.
pub(crate) fn package_power(items: &[Item]) -> Result<f64, &'static str> {
    let mut milliwatts = 0.0;
    let mut packages = 0;
    for item in items.iter().filter(|item| is_package(&item.name)) {
        match item.value {
            Some(value) if value > 0.0 && value <= MAX_PACKAGE_MILLIWATTS => milliwatts += value,
            _ => return Err("the counter reports no plausible power for a processor package"),
        }
        packages += 1;
    }
    if packages == 0 {
        return Err("the counter has no instance for a processor package");
    }
    Ok(milliwatts / 1000.0)
}

impl Source for CpuPowerSource {
    fn read(&mut self, _context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let query = match &self.state {
            Ok(query) => query,
            Err(reason) => {
                return SourceStatus::unavailable(CPU_POWER_NAME, CPU_POWER, reason.clone());
            }
        };
        let power = query
            .collect()
            .and_then(|()| query.read(0))
            .and_then(|array| package_power(&parse_items(&array)).map_err(str::to_owned));
        match power {
            Ok(watts) => {
                out.extend(Observation::new(Quantity::CpuPower, None, watts));
                SourceStatus::working(CPU_POWER_NAME, CPU_POWER)
            }
            Err(reason) => SourceStatus::unavailable(CPU_POWER_NAME, CPU_POWER, reason),
        }
    }
}

/// What the GPU engine counters say, by process and by engine type.
#[derive(Default)]
pub(crate) struct GpuUse {
    /// Percent of the busiest engine kind, by process id. A process that uses no GPU has no
    /// entry.
    pub by_process: HashMap<u32, f64>,
    /// Bytes of the memory of the cards that each process takes, by process id. Empty when the
    /// counter gives nothing.
    pub memory: HashMap<u32, u64>,
    /// Percent of the busiest engine of each type, which is what the machine's graphics are
    /// doing whichever process asks for it.
    pub by_engine: Vec<(String, f64)>,
}

/// GPU use of each process and of each kind of engine from the GPU engine counters. The counters
/// name the process in the instance, so no process is opened to read them, and one read serves
/// both uses.
pub(crate) struct ProcessGpu {
    state: Result<Query, String>,
    /// The memory has a query of its own, so that a system that lacks it keeps the use.
    memory: Result<Query, String>,
    /// The engine types seen so far; see [`gpu_by_engine`].
    engines: BTreeSet<String>,
}

impl ProcessGpu {
    /// Opens the counter and takes the baseline that the percentages are measured from.
    pub(crate) fn new() -> ProcessGpu {
        ProcessGpu {
            state: Query::open(&[r"\GPU Engine(*)\Utilization Percentage"])
                .and_then(|query| query.collect().map(|()| query)),
            memory: Query::open(&[r"\GPU Process Memory(*)\Dedicated Usage"]),
            engines: BTreeSet::new(),
        }
    }

    /// The use of the processes and of the engines now.
    pub(crate) fn read(&mut self) -> Result<GpuUse, String> {
        let query = self.state.as_ref().map_err(Clone::clone)?;
        query.collect()?;
        let instances = pairs(parse_items(&query.read(0)?));
        let memory = self
            .memory
            .as_ref()
            .ok()
            .and_then(|query| query.collect().and_then(|()| query.read(0)).ok())
            .map(|array| crate::winproc::gpu_memory_by_process(&pairs(parse_items(&array))))
            .unwrap_or_default();
        Ok(GpuUse {
            memory,
            by_process: crate::winproc::gpu_by_process(&instances),
            by_engine: gpu_by_engine(&instances, &mut self.engines),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// An array of `names.len()` items followed by their UTF-16 names, as the system lays it out
    /// when its base address is `base`.
    fn array(base: usize, items: &[(&str, u32, f64)]) -> Vec<u8> {
        let mut head = Vec::new();
        let mut tail = Vec::new();
        let names_at = base + items.len() * ITEM_SIZE;
        for (name, status, value) in items {
            let pointer = names_at + tail.len();
            head.extend(pointer.to_ne_bytes());
            head.extend(status.to_ne_bytes());
            head.extend([0u8; 4]);
            head.extend(value.to_ne_bytes());
            tail.extend(name.encode_utf16().chain([0]).flat_map(u16::to_ne_bytes));
        }
        head.extend(tail);
        head
    }

    fn item(name: &str, value: f64) -> Item {
        Item {
            name: name.to_owned(),
            value: Some(value),
        }
    }

    #[test]
    fn items_keep_their_names_and_only_valid_values() {
        let bytes = array(
            0x1000,
            &[
                ("0,0", 0, 87.5),
                ("0,1", 0xC0000BB8, 50.0),
                ("_Total", 1, 12.0),
            ],
        );
        let items = parse_array(&bytes, 0x1000, 3);
        assert_eq!(
            items,
            vec![
                item("0,0", 87.5),
                Item {
                    name: "0,1".to_owned(),
                    value: None
                },
                item("_Total", 12.0)
            ]
        );
    }

    #[test]
    fn a_name_pointing_outside_the_buffer_skips_the_item() {
        let mut bytes = array(0x1000, &[("0,0", 0, 1.0)]);
        bytes[..size_of::<usize>()].copy_from_slice(&0x9000usize.to_ne_bytes());
        assert!(parse_array(&bytes, 0x1000, 1).is_empty());
        assert!(parse_array(&bytes, 0x1000, usize::MAX).is_empty());
    }

    // Mistake caught: the clock of the core after a glitched one labelled as the glitched core's,
    // so that every core after it shows another core's clock.
    #[test]
    fn clocks_scale_the_base_frequency_per_core_in_core_order_and_keep_the_numbers_of_the_rest() {
        let performance = [
            item("0,1", 5000.0),
            item("0,0", 120.0),
            item("_Total", 99.0),
            item("0,2", 100.0),
        ];
        let frequency = [
            item("0,0", 3400.0),
            item("0,1", 3400.0),
            item("_Total", 3400.0),
            item("0,2", 3400.0),
        ];
        assert_eq!(
            clocks(&performance, &frequency),
            vec![(0, 4080.0), (2, 3400.0)]
        );
    }

    // Mistake caught: counting the instances of single cores, the memory or `_Total` into the
    // power, which would double it, or summing milliwatts as if they were watts.
    #[test]
    fn package_power_sums_the_whole_packages_only_and_in_watts() {
        let items = [
            item("RAPL_Package0_PKG", 30_000.0),
            item("RAPL_Package0_CORE", 20_000.0),
            item("RAPL_Package0_DRAM", 5_000.0),
            item("_Total", 55_000.0),
            item("RAPL_Package1_PKG", 20_000.0),
        ];
        assert_eq!(package_power(&items), Ok(50.0));
    }

    // Mistake caught: a zero or a partial sum recorded as the power of the processor when the
    // counter has no package, or a package without a plausible value.
    #[test]
    fn package_power_is_refused_without_a_package_or_a_plausible_value_for_each() {
        let parts = [
            item("RAPL_Package0_CORE", 20_000.0),
            item("_Total", 20_000.0),
        ];
        assert!(package_power(&parts).is_err());
        assert!(package_power(&[]).is_err());
        for value in [0.0, -5.0, 2_000_000.0] {
            assert!(package_power(&[item("RAPL_Package0_PKG", value)]).is_err());
        }
        let missing = Item {
            name: "RAPL_Package1_PKG".to_owned(),
            value: None,
        };
        assert!(package_power(&[item("RAPL_Package0_PKG", 30_000.0), missing]).is_err());
    }

    proptest! {
        #[test]
        #[cfg_attr(miri, ignore)]
        fn a_damaged_array_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..600), base in any::<usize>(), count in any::<usize>()) {
            let items = parse_array(&bytes, base, count);
            prop_assert!(items.len() <= MAX_ITEMS);
        }
    }
}
