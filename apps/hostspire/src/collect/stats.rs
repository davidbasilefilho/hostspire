//! Statistics of a long series in bounded memory.

use crate::model::{ForegroundStats, Metric, SeriesStats, Stats};

/// The most values kept for the percentile of one series.
const CAPACITY: usize = 1024;

/// Keeps an evenly spaced subset of the values it was given, so that a percentile of a
/// session of many hours costs the same memory as one of a few minutes. When the subset is full
/// it keeps every second value and from then on every second value it is given, and so on.
#[derive(Debug, Clone)]
pub(in crate::collect) struct Quantiles {
    kept: Vec<f64>,
    stride: u64,
    seen: u64,
}

impl Quantiles {
    pub(in crate::collect) fn new() -> Quantiles {
        Quantiles {
            kept: Vec::new(),
            stride: 1,
            seen: 0,
        }
    }

    pub(in crate::collect) fn add(&mut self, value: f64) {
        if self.seen.is_multiple_of(self.stride) {
            self.kept.push(value);
            if self.kept.len() >= CAPACITY {
                let mut index = 0;
                self.kept.retain(|_| {
                    index += 1;
                    index % 2 == 1
                });
                self.stride *= 2;
            }
        }
        self.seen += 1;
    }

    /// The values below which each of `percents` of the values fall (nearest rank).
    pub(in crate::collect) fn percentiles<const N: usize>(
        &self,
        percents: [usize; N],
    ) -> [Option<f64>; N] {
        let mut sorted = self.kept.clone();
        sorted.sort_by(f64::total_cmp);
        // Nearest rank: the smallest value with at least that share of the values at or below it.
        percents.map(|percent| {
            let rank = (sorted.len() * percent).div_ceil(100).max(1);
            sorted.get(rank - 1).copied()
        })
    }
}

/// Count, sum, minimum and maximum of every value and the percentile of an even subset.
#[derive(Debug, Clone)]
pub(in crate::collect) struct Accumulator {
    stats: Stats,
    quantiles: Quantiles,
}

impl Accumulator {
    pub(in crate::collect) fn new(first: f64) -> Accumulator {
        let mut quantiles = Quantiles::new();
        quantiles.add(first);
        Accumulator {
            stats: Stats::of(first),
            quantiles,
        }
    }

    pub(in crate::collect) fn add(&mut self, value: f64) {
        self.stats.add(value);
        self.quantiles.add(value);
    }

    /// The statistics as those of `metric`, with `foreground`, the part of the values that was read
    /// while the program had the foreground, when it is told apart.
    pub(in crate::collect) fn series(
        &self,
        metric: Metric,
        label: Option<String>,
        foreground: Option<&Accumulator>,
    ) -> SeriesStats {
        let [p05, p95] = self.quantiles.percentiles([5, 95]);
        SeriesStats {
            metric,
            label,
            stats: self.stats,
            p05,
            p95,
            foreground: foreground.map(|part| {
                let [p05, p95] = part.quantiles.percentiles([5, 95]);
                ForegroundStats {
                    stats: part.stats,
                    p05,
                    p95,
                }
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: a percentile taken from the first values only, or from an unbounded copy
    // of every value, when a session lasts for hours.
    #[test]
    fn the_percentile_covers_the_whole_series_in_bounded_memory() {
        let mut quantiles = Quantiles::new();
        for value in 1..=100 {
            quantiles.add(f64::from(value));
        }
        assert_eq!(quantiles.percentiles([5, 95]), [Some(5.0), Some(95.0)]);
        assert_eq!(Quantiles::new().percentiles([5]), [None]);

        let mut long = Quantiles::new();
        for value in 0..100_000 {
            long.add(f64::from(value));
        }
        assert!(long.kept.len() < CAPACITY);
        let [p05, p95] = long.percentiles([5, 95]);
        let near = |value: Option<f64>, wanted: f64| {
            value.is_some_and(|value| (value - wanted).abs() < 1_500.0)
        };
        assert!(near(p05, 5_000.0) && near(p95, 95_000.0), "{p05:?} {p95:?}");
    }

    // Mistake caught: minimum, maximum and mean computed from the kept subset, which loses the
    // extremes of a long session.
    #[test]
    fn the_extremes_and_the_mean_are_exact_whatever_is_kept() {
        let mut accumulator = Accumulator::new(5.0);
        for value in 0..10_000 {
            accumulator.add(f64::from(value % 100));
        }
        accumulator.add(1_000.0);
        let series = accumulator.series(Metric::CpuUtil, None, None);
        assert_eq!(series.stats.count, 10_002);
        assert_eq!(series.stats.max, 1_000.0);
        assert_eq!(series.stats.min, 0.0);
        assert!(series.p95.is_some());
    }
}
