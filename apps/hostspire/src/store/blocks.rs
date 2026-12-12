//! The binary forms of recent ticks, packed sample blocks and rollup blocks.
//!
//! Every form starts with a version byte, so a later layout can be told from this one, and is decoded
//! only here. Values are the whole numbers of steps of [`precision`](super::precision), never `f64`.
//!
//! - **Tick**: the readings of one instant. Series ids and values, both as LEB128.
//! - **Points**: one series over one hour. The instants as runs of equal gaps, which a steady sampling
//!   interval turns into one run, and the values as differences from the one before.
//! - **Aggregates**: minute rollups of one series over a day, or over the hour awaiting export. The
//!   minutes as runs of equal gaps, then one column each of counts, minimums, ranges and spreads, as
//!   differences or small non-negative numbers, so a steady metric costs a byte or two a minute.

use super::codec::{Reader, put, put_signed};
use super::instant::MINUTE_MS;
use super::precision::dequantise;
use super::{Stats, StoreError};

const VERSION: u8 = 1;

/// One reading of one series, in whole steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Point {
    pub(super) at: i64,
    pub(super) steps: i64,
}

/// Count, sum, minimum and maximum of the readings of one minute, in whole steps. Merging two of them
/// is integer arithmetic, so it is exact whatever the order or grouping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Aggregate {
    /// Start of the minute, in unix milliseconds.
    pub(super) minute: i64,
    pub(super) count: i64,
    pub(super) sum: i64,
    pub(super) min: i64,
    pub(super) max: i64,
}

fn overflow() -> StoreError {
    StoreError::Corrupt("a sum is too large to store".to_owned())
}

impl Aggregate {
    pub(super) fn of(minute: i64, steps: i64) -> Aggregate {
        Aggregate {
            minute,
            count: 1,
            sum: steps,
            min: steps,
            max: steps,
        }
    }

    /// Count, sum, minimum and maximum in real units, for a series that has `scale` steps to the unit.
    pub(super) fn stats(&self, scale: f64) -> Result<Stats, StoreError> {
        Ok(Stats {
            count: u64::try_from(self.count)
                .map_err(|_| StoreError::Corrupt("negative count".to_owned()))?,
            sum: self.sum as f64 / scale,
            min: dequantise(self.min, scale),
            max: dequantise(self.max, scale),
        })
    }

    /// Folds in another aggregate of the same minute.
    pub(super) fn merge(&mut self, other: &Aggregate) -> Result<(), StoreError> {
        self.count = self.count.checked_add(other.count).ok_or_else(overflow)?;
        self.sum = self.sum.checked_add(other.sum).ok_or_else(overflow)?;
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
        Ok(())
    }
}

// Ticks

pub(super) fn encode_tick(readings: &[(i64, i64)]) -> Vec<u8> {
    let mut out = vec![VERSION];
    put(&mut out, readings.len() as u64);
    for (series, steps) in readings {
        put(&mut out, *series as u64);
        put_signed(&mut out, *steps);
    }
    out
}

pub(super) fn decode_tick(bytes: &[u8]) -> Result<Vec<(i64, i64)>, StoreError> {
    let mut reader = Reader::new(bytes, "tick");
    if reader.byte()? != VERSION {
        return Err(reader.fail("unknown version"));
    }
    let count = reader.count()?;
    let mut readings = Vec::with_capacity(count);
    for _ in 0..count {
        let series = i64::try_from(reader.varint()?).map_err(|_| reader.fail("series"))?;
        readings.push((series, reader.signed()?));
    }
    Ok(readings)
}

// Runs of equal gaps

/// Writes gaps as `(gap, how many in a row)`.
fn put_runs(out: &mut Vec<u8>, gaps: impl Iterator<Item = u64>) {
    let mut current: Option<(u64, u64)> = None;
    let mut runs = Vec::new();
    for gap in gaps {
        current = match current {
            Some((value, run)) if value == gap => Some((value, run + 1)),
            Some(finished) => {
                runs.push(finished);
                Some((gap, 1))
            }
            None => Some((gap, 1)),
        };
    }
    runs.extend(current);
    put(out, runs.len() as u64);
    for (gap, run) in runs {
        put(out, gap);
        put(out, run);
    }
}

/// Reads runs written by [`put_runs`] back into exactly `total` gaps.
fn read_runs(reader: &mut Reader<'_>, total: usize) -> Result<Vec<u64>, StoreError> {
    let runs = reader.count()?;
    let mut gaps = Vec::with_capacity(total.min(1 << 16));
    for _ in 0..runs {
        let (gap, run) = (reader.varint()?, reader.varint()?);
        let run = usize::try_from(run).map_err(|_| reader.fail("run"))?;
        if gaps
            .len()
            .checked_add(run)
            .is_none_or(|length| length > total)
        {
            return Err(reader.fail("runs exceed the count"));
        }
        gaps.extend(std::iter::repeat_n(gap, run));
    }
    if gaps.len() != total {
        return Err(reader.fail("runs do not cover the count"));
    }
    Ok(gaps)
}

// Points

/// The points of one series, strictly increasing in time.
pub(super) fn encode_points(points: &[Point]) -> Result<Vec<u8>, StoreError> {
    let mut out = vec![VERSION];
    put(&mut out, points.len() as u64);
    let Some(first) = points.first() else {
        return Ok(out);
    };
    put_signed(&mut out, first.at);
    let gaps = points
        .windows(2)
        .map(|pair| {
            u64::try_from(pair[1].at - pair[0].at)
                .ok()
                .filter(|gap| *gap > 0)
        })
        .collect::<Option<Vec<u64>>>()
        .ok_or_else(|| StoreError::Corrupt("points are not in order".to_owned()))?;
    put_runs(&mut out, gaps.into_iter());
    let mut previous = 0;
    for point in points {
        put_signed(
            &mut out,
            point.steps.checked_sub(previous).ok_or_else(overflow)?,
        );
        previous = point.steps;
    }
    Ok(out)
}

pub(super) fn decode_points(bytes: &[u8]) -> Result<Vec<Point>, StoreError> {
    let mut reader = Reader::new(bytes, "sample block");
    if reader.byte()? != VERSION {
        return Err(reader.fail("unknown version"));
    }
    let count = reader.varint()?;
    if count == 0 {
        return if reader.is_empty() {
            Ok(Vec::new())
        } else {
            Err(reader.fail("trailing bytes"))
        };
    }
    let count = usize::try_from(count).map_err(|_| reader.fail("count"))?;
    let mut at = reader.signed()?;
    // At least one byte of value follows for each point, which bounds what the count may claim.
    if count > bytes.len() {
        return Err(reader.fail("count exceeds the data"));
    }
    let gaps = read_runs(&mut reader, count - 1)?;
    let mut points = Vec::with_capacity(count);
    let mut steps = 0i64;
    for index in 0..count {
        if index > 0 {
            at = i64::try_from(gaps[index - 1])
                .ok()
                .and_then(|gap| at.checked_add(gap))
                .ok_or_else(|| reader.fail("time"))?;
        }
        steps = steps
            .checked_add(reader.signed()?)
            .ok_or_else(|| reader.fail("value"))?;
        points.push(Point { at, steps });
    }
    if !reader.is_empty() {
        return Err(reader.fail("trailing bytes"));
    }
    Ok(points)
}

/// Merges new points into the existing ones of the same series and span. A point whose instant is
/// already there is not added, so storing the same data again changes nothing. Returns the merged
/// points and the ones that were new, both in time order.
pub(super) fn merge_points(existing: Vec<Point>, new: &[Point]) -> (Vec<Point>, Vec<Point>) {
    let mut fresh = Vec::new();
    let mut merged = Vec::with_capacity(existing.len() + new.len());
    let mut old = existing.into_iter().peekable();
    for point in new {
        while let Some(older) = old.next_if(|older| older.at < point.at) {
            merged.push(older);
        }
        if old
            .next_if(|older| older.at == point.at)
            .is_some_and(|older| {
                merged.push(older);
                true
            })
        {
            continue;
        }
        merged.push(*point);
        fresh.push(*point);
    }
    merged.extend(old);
    (merged, fresh)
}

/// The minute aggregates of points in time order.
pub(super) fn aggregate(points: &[Point]) -> Result<Vec<Aggregate>, StoreError> {
    let mut aggregates: Vec<Aggregate> = Vec::new();
    for point in points {
        let minute = point.at.div_euclid(MINUTE_MS) * MINUTE_MS;
        let reading = Aggregate::of(minute, point.steps);
        match aggregates.last_mut() {
            Some(last) if last.minute == minute => last.merge(&reading)?,
            _ => aggregates.push(reading),
        }
    }
    Ok(aggregates)
}

// Aggregates

/// The aggregates of one series, in time order with one per minute, relative to `base`, the start
/// of the span they belong to.
pub(super) fn encode_aggregates(
    base: i64,
    aggregates: &[Aggregate],
) -> Result<Vec<u8>, StoreError> {
    let mut out = vec![VERSION];
    put(&mut out, aggregates.len() as u64);
    let offsets = aggregates
        .iter()
        .map(|aggregate| {
            let offset = aggregate
                .minute
                .checked_sub(base)
                .filter(|offset| offset % MINUTE_MS == 0);
            offset.and_then(|offset| u64::try_from(offset / MINUTE_MS).ok())
        })
        .collect::<Option<Vec<u64>>>()
        .ok_or_else(|| StoreError::Corrupt("a minute lies outside its block".to_owned()))?;
    let Some(first) = offsets.first() else {
        return Ok(out);
    };
    put(&mut out, *first);
    let gaps = offsets
        .windows(2)
        .map(|pair| pair[1].checked_sub(pair[0]).filter(|gap| *gap > 0))
        .collect::<Option<Vec<u64>>>()
        .ok_or_else(|| StoreError::Corrupt("minutes are not in order".to_owned()))?;
    put_runs(&mut out, gaps.into_iter());

    let mut previous = 0i64;
    for aggregate in aggregates {
        put_signed(
            &mut out,
            aggregate.count.checked_sub(previous).ok_or_else(overflow)?,
        );
        previous = aggregate.count;
    }
    previous = 0;
    for aggregate in aggregates {
        put_signed(
            &mut out,
            aggregate.min.checked_sub(previous).ok_or_else(overflow)?,
        );
        previous = aggregate.min;
    }
    for aggregate in aggregates {
        put(
            &mut out,
            u64::try_from(aggregate.max - aggregate.min).map_err(|_| overflow())?,
        );
    }
    for aggregate in aggregates {
        // The sum lies between count times the minimum and count times the maximum.
        let floor = aggregate
            .count
            .checked_mul(aggregate.min)
            .ok_or_else(overflow)?;
        put(
            &mut out,
            u64::try_from(aggregate.sum - floor).map_err(|_| overflow())?,
        );
    }
    Ok(out)
}

pub(super) fn decode_aggregates(base: i64, bytes: &[u8]) -> Result<Vec<Aggregate>, StoreError> {
    let mut reader = Reader::new(bytes, "rollup block");
    if reader.byte()? != VERSION {
        return Err(reader.fail("unknown version"));
    }
    let count = reader.count()?;
    if count == 0 {
        return if reader.is_empty() {
            Ok(Vec::new())
        } else {
            Err(reader.fail("trailing bytes"))
        };
    }
    let mut offset = reader.varint()?;
    let gaps = read_runs(&mut reader, count - 1)?;
    let mut minutes = Vec::with_capacity(count);
    for index in 0..count {
        if index > 0 {
            offset = offset
                .checked_add(gaps[index - 1])
                .ok_or_else(|| reader.fail("minute"))?;
        }
        let minute = i64::try_from(offset)
            .ok()
            .and_then(|offset| offset.checked_mul(MINUTE_MS))
            .and_then(|offset| base.checked_add(offset))
            .ok_or_else(|| reader.fail("minute"))?;
        minutes.push(minute);
    }
    let mut counts = Vec::with_capacity(count);
    let mut previous = 0i64;
    for _ in 0..count {
        previous = previous
            .checked_add(reader.signed()?)
            .ok_or_else(|| reader.fail("count"))?;
        counts.push(previous);
    }
    let mut mins = Vec::with_capacity(count);
    previous = 0;
    for _ in 0..count {
        previous = previous
            .checked_add(reader.signed()?)
            .ok_or_else(|| reader.fail("minimum"))?;
        mins.push(previous);
    }
    let mut aggregates = Vec::with_capacity(count);
    let mut maxes = Vec::with_capacity(count);
    for min in &mins {
        let range = i64::try_from(reader.varint()?).map_err(|_| reader.fail("range"))?;
        maxes.push(
            min.checked_add(range)
                .ok_or_else(|| reader.fail("maximum"))?,
        );
    }
    for index in 0..count {
        let spread = i64::try_from(reader.varint()?).map_err(|_| reader.fail("spread"))?;
        let sum = counts[index]
            .checked_mul(mins[index])
            .and_then(|floor| floor.checked_add(spread))
            .ok_or_else(|| reader.fail("sum"))?;
        if counts[index] < 1 {
            return Err(reader.fail("an empty minute"));
        }
        aggregates.push(Aggregate {
            minute: minutes[index],
            count: counts[index],
            sum,
            min: mins[index],
            max: maxes[index],
        });
    }
    if !reader.is_empty() {
        return Err(reader.fail("trailing bytes"));
    }
    Ok(aggregates)
}

/// Merges new aggregates into the existing ones of the same series and span, adding the readings of
/// minutes they share.
pub(super) fn merge_aggregates(
    existing: Vec<Aggregate>,
    new: &[Aggregate],
) -> Result<Vec<Aggregate>, StoreError> {
    let mut merged = Vec::with_capacity(existing.len() + new.len());
    let mut old = existing.into_iter().peekable();
    for aggregate in new {
        while let Some(older) = old.next_if(|older| older.minute < aggregate.minute) {
            merged.push(older);
        }
        match old.next_if(|older| older.minute == aggregate.minute) {
            Some(mut same) => {
                same.merge(aggregate)?;
                merged.push(same);
            }
            None => merged.push(*aggregate),
        }
    }
    merged.extend(old);
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::super::precision::{quantise, scale};
    use super::super::{Metric, resolution};
    use super::*;

    /// A small deterministic generator, so a failing case can be replayed from its seed.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, bound: u64) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) % bound
        }
    }

    /// An hour of one metric: a steady interval with gaps where readings are missing and the odd
    /// interval change, and values from a flat line to white noise over the whole range.
    fn an_hour(rng: &mut Rng) -> (Vec<(i64, f64)>, i64) {
        let hour = 1_772_409_600_000;
        let interval = [1_000, 2_000, 5_000][rng.below(3) as usize];
        let noise = [0, 3, 1_000_000][rng.below(3) as usize] as f64 / 10.0;
        let (mut at, mut value) = (
            hour + rng.below(interval as u64) as i64,
            rng.below(2_000) as f64 / 10.0,
        );
        let mut readings = Vec::new();
        while at < hour + 3_600_000 {
            if rng.below(12) != 0 {
                readings.push((at, value));
            }
            at += if rng.below(500) == 0 {
                interval * (2 + rng.below(40) as i64)
            } else {
                interval
            };
            value += (rng.below(2_001) as f64 - 1_000.0) / 1_000.0 * noise;
        }
        (readings, hour)
    }

    /// Catches a reading shifted, moved by more than half a step, or a gap filled; and rollups that lose or add a reading when merged.
    #[test]
    fn what_is_stored_is_read_back_within_the_resolution_gaps_included() {
        for seed in 1..60u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            for metric in [
                Metric::CpuUtil,
                Metric::MemUsed,
                Metric::NetReceive,
                Metric::GpuClock,
            ] {
                let (readings, hour) = an_hour(&mut rng);
                let scale = scale(metric);
                let points: Vec<Point> = readings
                    .iter()
                    .filter_map(|(at, value)| {
                        quantise(*value, scale).map(|steps| Point { at: *at, steps })
                    })
                    .collect();

                let back = decode_points(&encode_points(&points).unwrap()).unwrap();

                assert_eq!(back, points, "seed {seed} {metric:?}");
                assert_eq!(
                    back.len(),
                    readings.len(),
                    "seed {seed}: a gap was filled or a reading lost"
                );
                for (point, (at, value)) in back.iter().zip(&readings) {
                    assert_eq!(point.at, *at);
                    let error = (dequantise(point.steps, scale) - value).abs();
                    assert!(
                        error <= resolution(metric) / 2.0 + 1e-9,
                        "seed {seed} {metric:?}: {error}"
                    );
                }

                // Rollups: split anywhere, aggregate the parts, merge them back in a random order.
                let whole = aggregate(&back).unwrap();
                let cut = rng.below(back.len() as u64 + 1) as usize;
                let (head, tail) = back.split_at(cut);
                let (first, second) = (aggregate(head).unwrap(), aggregate(tail).unwrap());
                let merged = if rng.below(2) == 0 {
                    merge_aggregates(first, &second).unwrap()
                } else {
                    merge_aggregates(second, &first).unwrap()
                };
                assert_eq!(
                    merged, whole,
                    "seed {seed} {metric:?}: merging changed the rollups"
                );
                assert_eq!(
                    decode_aggregates(hour, &encode_aggregates(hour, &whole).unwrap()).unwrap(),
                    whole
                );
                assert_eq!(
                    whole.iter().map(|a| a.count).sum::<i64>(),
                    back.len() as i64
                );
                assert_eq!(
                    whole.iter().map(|a| a.sum).sum::<i64>(),
                    back.iter().map(|p| p.steps).sum::<i64>()
                );
            }
        }
    }

    /// Catches a truncated block, or one of another version, read as if it were whole.
    #[test]
    fn damaged_blocks_are_refused_not_misread() {
        let points: Vec<Point> = (0..50)
            .map(|index| Point {
                at: 1_000 + 2_000 * index,
                steps: 400 + index % 7,
            })
            .collect();
        let aggregates = aggregate(&points).unwrap();
        let encoded = [
            (encode_points(&points).unwrap(), 0),
            (encode_aggregates(0, &aggregates).unwrap(), 1),
            (encode_tick(&[(1, 5), (2, -7)]), 2),
        ];
        let decode = |kind: i32, bytes: &[u8]| match kind {
            0 => decode_points(bytes).map(drop),
            1 => decode_aggregates(0, bytes).map(drop),
            _ => decode_tick(bytes).map(drop),
        };
        for (bytes, kind) in &encoded {
            assert!(decode(*kind, bytes).is_ok());
            for length in 0..bytes.len() {
                assert!(
                    decode(*kind, &bytes[..length]).is_err(),
                    "kind {kind}: a prefix of {length} bytes was accepted"
                );
            }
            let mut other_version = bytes.clone();
            other_version[0] = 9;
            assert!(
                decode(*kind, &other_version).is_err(),
                "kind {kind}: a block of another version was read"
            );
        }
    }
}
