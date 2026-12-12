//! Minute rollups must merge exactly: any grouping of them equals a direct summary of the readings,
//! however the readings were batched, packed, supplemented late or replayed.

use std::collections::BTreeMap;

use time::Duration;

use super::common::{Rng, TempDir, at, open, reading, sample};
use super::model::{Metric, Sample, Stats};
use super::store::{Period, Store, resolution};

type Key = (Metric, Option<String>);
type Summary = BTreeMap<Key, Stats>;

const SERIES: [(Metric, &[Option<&str>]); 4] = [
    (Metric::CpuUtil, &[None]),
    (Metric::CpuCoreUtil, &[Some("0"), Some("1"), Some("2")]),
    (Metric::DiskFree, &[Some("C:"), Some("D:")]),
    (Metric::GpuTemp, &[None]),
];

/// What a reading amounts to: its series and its value as a whole number of the metric's resolution.
type Generated = (Key, i64);

/// Samples every 10 seconds for a number of minutes, each reading present with probability 2/3
/// because an unavailable reading is simply absent. Values are whole numbers of the resolution.
fn generate(rng: &mut Rng, minutes: i64) -> (Vec<Sample>, Vec<Generated>) {
    let (mut samples, mut generated) = (Vec::new(), Vec::new());
    for tick in 0..minutes * 6 {
        let mut readings = Vec::new();
        for (metric, labels) in SERIES {
            for label in labels {
                if rng.below(3) != 0 {
                    let steps = rng.below(2_000_000) as i64 - 1_000_000;
                    readings.push(reading(metric, *label, steps as f64 * resolution(metric)));
                    generated.push(((metric, label.map(str::to_owned)), steps));
                }
            }
        }
        samples.push(sample(at(1, 0, 0) + Duration::seconds(10 * tick), readings));
    }
    (samples, generated)
}

/// The summary computed directly from the readings, in whole steps, with no storage involved.
fn direct(generated: &[Generated]) -> BTreeMap<Key, (u64, i64, i64, i64)> {
    let mut summary: BTreeMap<Key, (u64, i64, i64, i64)> = BTreeMap::new();
    for (key, steps) in generated {
        let entry = summary
            .entry(key.clone())
            .or_insert((0, 0, i64::MAX, i64::MIN));
        *entry = (
            entry.0 + 1,
            entry.1 + steps,
            entry.2.min(*steps),
            entry.3.max(*steps),
        );
    }
    summary
}

fn stored(store: &Store, start_minute: i64, end_minute: i64) -> (Summary, u64) {
    let period = Period::new(at(1, start_minute, 0), at(1, end_minute, 0)).unwrap();
    let summary = store.summary(period).unwrap();
    let map = summary
        .series
        .iter()
        .map(|series| ((series.metric, series.label.clone()), series.stats))
        .collect();
    (map, summary.minutes)
}

/// Whether a stored summary is the direct one: the same readings, and sums that are the whole number
/// of steps the readings add up to.
fn assert_matches(
    seed: u64,
    what: &str,
    summary: &Summary,
    expected: &BTreeMap<Key, (u64, i64, i64, i64)>,
) {
    assert_eq!(
        summary.keys().collect::<Vec<_>>(),
        expected.keys().collect::<Vec<_>>(),
        "seed {seed} {what}"
    );
    for ((key, stats), (count, sum, min, max)) in summary.iter().zip(expected.values()) {
        let step = resolution(key.0);
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0);
        assert_eq!(stats.count, *count, "seed {seed} {what} {key:?}");
        assert_eq!(
            (stats.sum / step).round() as i64,
            *sum,
            "seed {seed} {what} {key:?}: the sum is not exact"
        );
        assert!(
            close(stats.sum, *sum as f64 * step),
            "seed {seed} {what} {key:?}"
        );
        assert!(
            close(stats.min, *min as f64 * step) && close(stats.max, *max as f64 * step),
            "seed {seed} {what} {key:?}"
        );
    }
}

/// Merges the pieces in a random order and grouping, as any reader of rollups may.
fn merge_in_any_grouping(rng: &mut Rng, mut pieces: Vec<Stats>) -> Stats {
    while pieces.len() > 1 {
        let first = pieces.swap_remove(rng.below(pieces.len() as u64) as usize);
        let second = rng.below(pieces.len() as u64) as usize;
        pieces[second].merge(&first);
    }
    pieces.pop().unwrap()
}

/// Records in random batches, packs at a random moment so that later batches are late data for a
/// packed hour, and replays earlier batches now and then.
fn record_in_batches(store: &mut Store, rng: &mut Rng, samples: &[Sample]) {
    let mut rest = samples;
    let mut done = 0;
    let pack_after = rng.below(samples.len() as u64);
    while !rest.is_empty() {
        let size = 1 + rng.below(7) as usize;
        let (batch, tail) = rest.split_at(size.min(rest.len()));
        store.record_samples(batch).unwrap();
        done += batch.len();
        rest = tail;
        if done as u64 >= pack_after && rng.below(4) == 0 {
            store.pack(at(2, 0, 0)).unwrap();
        }
        if rng.below(5) == 0 {
            let from = rng.below(done as u64) as usize;
            store
                .record_samples(&samples[from..done.min(from + 5)])
                .unwrap();
        }
    }
}

/// Catches rollups that lose or repeat a reading however readings are batched, packed, supplemented late or replayed, or that merge differently by grouping.
#[test]
#[cfg_attr(miri, ignore)]
fn rollups_merged_in_any_grouping_equal_a_direct_summary() {
    for seed in 0..40 {
        let mut rng = Rng::new(seed);
        let minutes = 5 + rng.below(40) as i64;
        let (samples, generated) = generate(&mut rng, minutes);
        let dir = TempDir::new("rollups");
        let mut store = open(&dir);
        record_in_batches(&mut store, &mut rng, &samples);
        let expected = direct(&generated);

        let check = |store: &Store, rng: &mut Rng, when: &str| {
            let (whole, whole_minutes) = stored(store, 0, minutes);
            assert_matches(seed, when, &whole, &expected);
            assert_eq!(whole_minutes, minutes as u64, "seed {seed} {when}");

            // Cut the period into consecutive pieces at random minutes and merge their summaries back.
            let mut cuts: Vec<i64> = (0..1 + rng.below(6))
                .map(|_| 1 + rng.below(minutes as u64 - 1) as i64)
                .collect();
            cuts.extend([0, minutes]);
            cuts.sort_unstable();
            cuts.dedup();
            let mut pieces: BTreeMap<Key, Vec<Stats>> = BTreeMap::new();
            let mut piece_minutes = 0;
            for window in cuts.windows(2) {
                let (summary, count) = stored(store, window[0], window[1]);
                piece_minutes += count;
                for (key, stats) in summary {
                    pieces.entry(key).or_default().push(stats);
                }
            }
            assert_eq!(piece_minutes, whole_minutes, "seed {seed} {when}");
            let merged: Summary = pieces
                .into_iter()
                .map(|(key, stats)| (key, merge_in_any_grouping(rng, stats)))
                .collect();
            assert_matches(
                seed,
                &format!("{when}, pieces {cuts:?}"),
                &merged,
                &expected,
            );
        };
        check(&store, &mut rng, "as recorded");
        store.pack(at(2, 0, 0)).unwrap();
        check(&store, &mut rng, "after packing");
    }
}
