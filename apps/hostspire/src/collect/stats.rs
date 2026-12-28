//! Statistics of a long series in bounded memory.

use crate::model::{ForegroundStats, Metric, SeriesStats, Stats};

/// The most values kept for the percentile of one series.
const CAPACITY: usize = 1024;

/// Keeps an evenly spaced subset of the values it was given, so that the 95th percentile of a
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

    /// The value below which 95% of the values fall (nearest rank).
    pub(in crate::collect) fn p95(&self) -> Option<f64> {
        if self.kept.is_empty() {
            return None;
        }
        let mut sorted = self.kept.clone();
        sorted.sort_by(f64::total_cmp);
        // Nearest rank: the smallest value with at least 95% of the values at or below it.
        let rank = (sorted.len() * 95).div_ceil(100).max(1);
        sorted.get(rank - 1).copied()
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
        SeriesStats {
            metric,
            label,
            stats: self.stats,
            p95: self.quantiles.p95(),
            foreground: foreground.map(|part| ForegroundStats {
                stats: part.stats,
                p95: part.quantiles.p95(),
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
        assert_eq!(quantiles.p95(), Some(95.0));

        let mut long = Quantiles::new();
        for value in 0..100_000 {
            long.add(f64::from(value));
        }
        assert!(long.kept.len() < CAPACITY);
        let p95 = long.p95().expect("values");
        assert!((p95 - 95_000.0).abs() < 1_500.0, "{p95}");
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
