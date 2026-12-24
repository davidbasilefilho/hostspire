//! What the Windows performance counters say about a stutter, worked out from their values.
//!
//! The counters themselves are read by the Windows module. The arithmetic and the reading of
//! instance names are kept here, apart from the calls, so that fixtures test them on every
//! system.

use std::collections::{BTreeMap, BTreeSet};

/// The longest a disk operation can have taken for the mean to be a reading, in milliseconds.
/// More is a counter glitch.
const MOST_LATENCY_MS: f64 = 60_000.0;

/// The most engine types that are told apart. A graphics card has a handful; the cap keeps the
/// number of series bounded whatever names a driver invents.
const MOST_ENGINE_TYPES: usize = 16;

/// The most characters of the name of an engine type.
const MOST_ENGINE_NAME: usize = 32;

/// The mean time of a disk operation in milliseconds, from the counters that give it in seconds
/// per operation and the operations a second.
///
/// A disk that did nothing in the interval has no latency, whatever the counter says about it:
/// without the operations the number would be a zero, which would pull down every average.
pub(crate) fn latency_ms(seconds_per_operation: f64, operations_per_second: f64) -> Option<f64> {
    let milliseconds = seconds_per_operation * 1000.0;
    (operations_per_second > 0.0 && (0.0..=MOST_LATENCY_MS).contains(&milliseconds))
        .then_some(milliseconds)
}

/// A percentage of the machine. A value a little over 100 is rounding in the counter and is
/// capped; anything further off, or negative, is no reading.
pub(crate) fn percent(value: f64) -> Option<f64> {
    (0.0..=110.0).contains(&value).then_some(value.min(100.0))
}

/// A count or a rate, which cannot be negative.
pub(crate) fn non_negative(value: f64) -> Option<f64> {
    (value.is_finite() && value >= 0.0).then_some(value)
}

/// The system memory in use by all the graphics adapters together, in bytes, from the instances
/// of the shared usage counter. `None` when no instance has a valid value, so that a counter with
/// no adapter is not a zero.
pub(crate) fn shared_usage(instances: &[(String, Option<f64>)]) -> Option<f64> {
    instances
        .iter()
        .filter_map(|(_, value)| value.and_then(non_negative))
        .reduce(|sum, bytes| sum + bytes)
}

/// The name of an engine type as a label: the characters a driver uses, no more of them than
/// [`MOST_ENGINE_NAME`].
fn engine_label(kind: &str) -> String {
    kind.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ' '))
        .take(MOST_ENGINE_NAME)
        .collect()
}

/// The type that Linux gives an engine too, for one that a driver of Windows names more finely, such
/// as `VideoDecode` or `Compute_0`.
fn common_type(kind: &str) -> Option<&'static str> {
    let kind = kind.to_ascii_lowercase();
    [
        ("compute", "Compute"),
        ("video", "Video"),
        ("copy", "Copy"),
        ("3d", "3D"),
    ]
    .into_iter()
    .find_map(|(word, common)| kind.contains(word).then_some(common))
}

/// The use of the engines of each type, in percent, from the instances of the GPU engine
/// counter, sorted by type.
///
/// An instance is named like `pid_1234_luid_0x00000000_0x0000AB12_phys_0_eng_3_engtype_3D`: a
/// process, and the engine of an adapter that it used. The use of an engine is the sum over the
/// processes that used it, which is at most 100. Of the engines of one type, on all adapters, the
/// busiest gives the value of the type, so that a card with several copy engines is not 400%.
/// Types that Linux does not tell apart are there under the name they share as well, so that the two
/// systems compare: `VideoDecode` and `VideoEncode` give a `Video` too, the busiest of them.
///
/// `known` holds the types seen so far, up to [`MOST_ENGINE_TYPES`]. The counter lists an engine
/// only while a process uses it, so a known type that is not listed is idle and has a use of
/// zero, and the types come out the same on every tick.
pub(crate) fn gpu_by_engine(
    instances: &[(String, Option<f64>)],
    known: &mut BTreeSet<String>,
) -> Vec<(String, f64)> {
    let mut engines: BTreeMap<(String, &str), f64> = BTreeMap::new();
    for (name, value) in instances {
        let Some(value) = value.and_then(non_negative) else {
            continue;
        };
        let Some((head, kind)) = name.split_once("_engtype_") else {
            continue;
        };
        let kind = engine_label(kind);
        if kind.is_empty() {
            continue;
        }
        let engine = head.split_once("_luid_").map_or(head, |(_, rest)| rest);
        *engines.entry((kind, engine)).or_insert(0.0) += value;
    }
    let mut busiest: BTreeMap<String, f64> = BTreeMap::new();
    for ((kind, _), sum) in engines {
        let slot = busiest.entry(kind).or_insert(0.0);
        *slot = slot.max(sum.min(100.0));
    }
    for (kind, percent) in busiest.clone() {
        if let Some(common) = common_type(&kind) {
            let slot = busiest.entry(common.to_owned()).or_insert(0.0);
            *slot = slot.max(percent);
        }
    }
    for kind in busiest.keys() {
        if known.len() < MOST_ENGINE_TYPES {
            known.insert(kind.clone());
        }
    }
    known
        .iter()
        .map(|kind| (kind.clone(), busiest.get(kind).copied().unwrap_or(0.0)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance(name: &str, value: f64) -> (String, Option<f64>) {
        (name.to_owned(), Some(value))
    }

    // Mistake caught: the zero a counter gives for a disk that did nothing recorded as a latency
    // (which pulls down the mean of every session), or seconds recorded as milliseconds.
    #[test]
    fn a_latency_is_in_milliseconds_and_only_for_a_disk_that_did_something() {
        assert_eq!(latency_ms(0.0125, 40.0), Some(12.5));
        assert_eq!(latency_ms(0.0, 0.0), None);
        assert_eq!(latency_ms(0.004, 0.0), None);
        assert_eq!(latency_ms(-0.001, 5.0), None);
        assert_eq!(latency_ms(f64::NAN, 5.0), None);
        assert_eq!(latency_ms(3_600.0, 5.0), None, "an hour is a glitch");
    }

    // Mistake caught: a percentage a little over 100 dropped as a glitch, which leaves a gap in
    // the series of a machine that is fully busy, or a nonsensical one kept.
    #[test]
    fn a_percentage_is_capped_a_little_over_100_and_refused_far_off() {
        assert_eq!(percent(42.5), Some(42.5));
        assert_eq!(percent(100.0000001), Some(100.0));
        assert_eq!(percent(-0.5), None);
        assert_eq!(percent(250.0), None);
        assert_eq!(percent(f64::NAN), None);
    }

    // Mistake caught: the adapters of a machine with two graphics cards counted once, or an
    // adapter without a valid value read as zero and hiding that the counter says nothing.
    #[test]
    fn shared_memory_is_the_sum_of_the_adapters_and_nothing_without_a_valid_one() {
        let adapters = [
            instance("luid_0x0_0xA_phys_0", 1_000.0),
            instance("luid_0x0_0xB_phys_0", 250.0),
            ("luid_0x0_0xC_phys_0".to_owned(), None),
            instance("luid_0x0_0xD_phys_0", -5.0),
        ];
        assert_eq!(shared_usage(&adapters), Some(1_250.0));
        assert_eq!(
            shared_usage(&[("luid_0x0_0xC_phys_0".to_owned(), None)]),
            None
        );
        assert_eq!(shared_usage(&[]), None);
    }

    // Mistake caught: the engines of one type added up (a card with four copy engines at 30%
    // each shown as 120), the processes of one engine not added (the engine looks idle while
    // three programs share it), and a type that is idle vanishing from the series instead of
    // being zero.
    #[test]
    fn engines_are_summed_over_processes_then_the_busiest_of_each_type_wins() {
        let mut known = BTreeSet::new();
        let instances = [
            instance("pid_10_luid_0x0_0xA_phys_0_eng_0_engtype_3D", 30.0),
            instance("pid_20_luid_0x0_0xA_phys_0_eng_0_engtype_3D", 40.0),
            instance("pid_10_luid_0x0_0xA_phys_0_eng_1_engtype_3D", 10.0),
            instance("pid_10_luid_0x0_0xB_phys_0_eng_0_engtype_3D", 15.0),
            instance("pid_10_luid_0x0_0xA_phys_0_eng_2_engtype_Copy", 30.0),
            instance("pid_10_luid_0x0_0xA_phys_0_eng_3_engtype_Copy", 30.0),
            instance("pid_10_luid_0x0_0xA_phys_0_eng_4_engtype_Copy", 30.0),
            (
                "pid_30_luid_0x0_0xA_phys_0_eng_5_engtype_Compute".to_owned(),
                None,
            ),
            instance("pid_30_luid_0x0_0xA_phys_0_eng_6", 99.0),
        ];
        assert_eq!(
            gpu_by_engine(&instances, &mut known),
            vec![("3D".to_owned(), 70.0), ("Copy".to_owned(), 30.0)]
        );
        let idle = [instance("pid_10_luid_0x0_0xA_phys_0_eng_0_engtype_3D", 5.0)];
        assert_eq!(
            gpu_by_engine(&idle, &mut known),
            vec![("3D".to_owned(), 5.0), ("Copy".to_owned(), 0.0)]
        );
    }

    // Mistake caught: a driver that names an engine type for each process or each run growing the
    // series of a machine without bound.
    #[test]
    fn the_engine_types_are_bounded_and_their_names_are_clean() {
        let mut known = BTreeSet::new();
        let many: Vec<_> = (0..40)
            .map(|index| {
                instance(
                    &format!("pid_1_luid_0x0_0xA_phys_0_eng_{index}_engtype_T{index:02}"),
                    1.0,
                )
            })
            .collect();
        assert_eq!(gpu_by_engine(&many, &mut known).len(), MOST_ENGINE_TYPES);

        let mut known = BTreeSet::new();
        let odd = [instance(
            "pid_1_luid_0x0_0xA_phys_0_eng_0_engtype_Se/cu\\rity",
            1.0,
        )];
        assert_eq!(gpu_by_engine(&odd, &mut known)[0].0, "Security");
    }

    // Mistake caught: decoding on Windows and on Linux in series of different names, so that two
    // machines that play the same video do not compare, or the finer type lost.
    #[test]
    fn a_finer_type_is_there_under_the_name_that_linux_uses_too() {
        let instances = [
            instance("pid_1_luid_0x0_0xA_phys_0_eng_1_engtype_VideoDecode", 20.0),
            instance("pid_1_luid_0x0_0xA_phys_0_eng_2_engtype_VideoEncode", 5.0),
        ];
        assert_eq!(
            gpu_by_engine(&instances, &mut BTreeSet::new()),
            vec![
                ("Video".to_owned(), 20.0),
                ("VideoDecode".to_owned(), 20.0),
                ("VideoEncode".to_owned(), 5.0)
            ]
        );
    }
}
