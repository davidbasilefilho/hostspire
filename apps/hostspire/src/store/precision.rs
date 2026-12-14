//! How precisely each metric is kept.
//!
//! Every stored reading is rounded to a whole number of steps, the *resolution* of its metric, so a
//! reading is off by at most half a step. Sums, minimums and maximums of rollups are exact in those
//! whole numbers, which is why rollups merge without error: the only loss is the rounding of each
//! reading, once, when it is stored.
//!
//! | Unit | Resolution |
//! |---|---|
//! | percent, degrees Celsius, watts, frames per second, events per second | 0.1 |
//! | the time in interrupts and in deferred procedure calls (percent) | 0.01 |
//! | volts | 0.001 |
//! | plain numbers such as the load average, milliseconds | 0.01 |
//! | megahertz, revolutions per minute | 1 |
//! | bytes | 1 MiB |
//! | bytes per second | 256 bytes per second |
//!
//! A series keeps the scale it was created with, so changing this table never changes what was stored.

use super::{Metric, Unit};

/// Quantised values stay within this, so sums over a minute, a day and a year fit in 64 bits.
pub(super) const LIMIT: i64 = 1 << 40;

/// The size of one step of a metric, in the unit of its readings. A stored reading differs from the
/// reading by at most half of it.
pub fn resolution(metric: Metric) -> f64 {
    1.0 / scale(metric)
}

/// Steps per unit. Powers of ten and of two, so dividing a stored number by it gives back the
/// closest `f64` to the decimal a person expects, and a power of two exactly.
pub(super) fn scale(metric: Metric) -> f64 {
    match metric {
        // These are usually a fraction of a percent, which a step of a tenth would round away.
        Metric::CpuInterrupt | Metric::CpuDpc => 100.0,
        _ => match metric.unit() {
            Unit::Percent
            | Unit::Celsius
            | Unit::Watts
            | Unit::FramesPerSecond
            | Unit::PerSecond => 10.0,
            Unit::Volts => 1000.0,
            Unit::Count | Unit::Milliseconds => 100.0,
            Unit::Megahertz | Unit::Rpm => 1.0,
            Unit::Bytes => 1.0 / 1_048_576.0,
            Unit::BytesPerSecond => 1.0 / 256.0,
        },
    }
}

/// The reading as a whole number of steps, or `None` when it is not a finite number: an unavailable
/// reading is absent, never zero.
pub(super) fn quantise(value: f64, scale: f64) -> Option<i64> {
    value
        .is_finite()
        .then(|| (value * scale).round().clamp(-(LIMIT as f64), LIMIT as f64) as i64)
}

pub(super) fn dequantise(steps: i64, scale: f64) -> f64 {
    steps as f64 / scale
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: the time in interrupts and the latency of a disk stored in the tenths of the
    // other percentages and times, where a healthy machine reads as zero and the readings that
    // tell a fast disk from a slow one cannot be told apart.
    #[test]
    fn small_interrupt_times_and_latencies_survive_storage() {
        for (metric, value) in [
            (Metric::CpuInterrupt, 0.03),
            (Metric::CpuDpc, 0.47),
            (Metric::DiskReadLatency, 0.05),
        ] {
            let scale = scale(metric);
            let steps = quantise(value, scale).expect("a finite value");
            let back = dequantise(steps, scale);
            assert!(
                (back - value).abs() <= resolution(metric) / 2.0 + 1e-9,
                "{metric:?}: {value} came back as {back}"
            );
            assert!(back > 0.0, "{metric:?}: {value} came back as zero");
        }
    }
}
