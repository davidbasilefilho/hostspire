//! The 10 second series of a session, kept as long as the session.
//!
//! A reading is quantised to the resolution of its metric (see [`resolution`](super::resolution)), and a
//! series is stored as the differences between neighbouring steps in LEB128, so the slow-moving readings of
//! a long session cost about one byte each. The binary form is private to the database; the type
//! serialises to plain JSON for the data repository, where the compression of the hour file takes over.
//!
//! Binary layout: a version byte, the interval in seconds, the start in milliseconds, the number of
//! tracks, then for each track its metric name, its label (empty when there is none), its scale as 8
//! bytes, the number of points and one code per point. A code is 0 for an unavailable reading and
//! otherwise 1 plus the zigzag difference from the previous available point.

use serde::{Deserialize, Serialize};

use super::codec::{Reader, put, put_text, unzigzag, zigzag};
use super::instant::{from_ms, to_ms};
use super::precision::{LIMIT, dequantise, quantise, scale};
use super::{Metric, OffsetDateTime, StoreError};

const VERSION: u8 = 1;

/// One metric over the points of a series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    /// What is measured.
    pub metric: Metric,
    /// Which instance of the metric, such as a core or a sensor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Steps per unit: a point of value `q` stands for `q / scale`.
    pub scale: f64,
    /// One entry per point of the series. `None` is a reading that was unavailable, which is never a zero.
    pub values: Vec<Option<i64>>,
}

impl Track {
    /// Quantises readings to the resolution of the metric. Readings that are not finite become unavailable.
    pub fn new(metric: Metric, label: Option<String>, readings: &[Option<f64>]) -> Track {
        let scale = scale(metric);
        let values = readings
            .iter()
            .map(|reading| reading.and_then(|value| quantise(value, scale)))
            .collect();
        Track {
            metric,
            label,
            scale,
            values,
        }
    }

    /// The reading at a point, absent when it was unavailable.
    pub fn reading(&self, index: usize) -> Option<f64> {
        self.values
            .get(index)
            .copied()
            .flatten()
            .map(|steps| dequantise(steps, self.scale))
    }
}

/// The main metrics of a session at a fixed interval, usually 10 seconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSeries {
    /// The instant of the first point.
    #[serde(with = "time::serde::rfc3339")]
    pub start: OffsetDateTime,
    /// Seconds between points.
    pub interval_seconds: u32,
    /// One track per metric and label. Tracks shorter than the longest are unavailable beyond their end.
    pub tracks: Vec<Track>,
}

impl SessionSeries {
    /// The instant of a point.
    pub fn time_of(&self, index: usize) -> OffsetDateTime {
        let seconds = i64::from(self.interval_seconds)
            .saturating_mul(i64::try_from(index).unwrap_or(i64::MAX));
        self.start.saturating_add(time::Duration::seconds(seconds))
    }

    /// The compact binary form kept in the database.
    pub(super) fn encode(&self) -> Result<Vec<u8>, StoreError> {
        let mut out = vec![VERSION];
        put(&mut out, u64::from(self.interval_seconds));
        put(&mut out, zigzag(to_ms(self.start)?));
        put(&mut out, self.tracks.len() as u64);
        for track in &self.tracks {
            put_text(&mut out, track.metric.name());
            put_text(&mut out, track.label.as_deref().unwrap_or(""));
            out.extend_from_slice(&track.scale.to_le_bytes());
            put(&mut out, track.values.len() as u64);
            let mut previous = 0;
            for value in &track.values {
                match value {
                    None => out.push(0),
                    Some(value) if value.abs() <= LIMIT => {
                        put(&mut out, zigzag(value - previous) + 1);
                        previous = *value;
                    }
                    Some(_) => {
                        return Err(StoreError::InvalidSeries(
                            "a value is too large to store".to_owned(),
                        ));
                    }
                }
            }
        }
        Ok(out)
    }

    /// Reads the binary form back, refusing anything that is not exactly what [`SessionSeries::encode`] wrote.
    pub(super) fn decode(bytes: &[u8]) -> Result<SessionSeries, StoreError> {
        let mut reader = Reader::new(bytes, "session series");
        if reader.byte()? != VERSION {
            return Err(reader.fail("unknown version"));
        }
        let interval_seconds =
            u32::try_from(reader.varint()?).map_err(|_| reader.fail("interval"))?;
        let start = from_ms(reader.signed()?)?;
        let track_count = reader.count()?;
        let mut tracks = Vec::with_capacity(track_count);
        for _ in 0..track_count {
            let name = reader.text()?;
            let metric = Metric::from_name(&name).ok_or_else(|| reader.fail("unknown metric"))?;
            let label = Some(reader.text()?).filter(|label| !label.is_empty());
            let scale = f64::from_le_bytes(
                reader
                    .take(8)?
                    .try_into()
                    .map_err(|_| reader.fail("scale"))?,
            );
            if !(scale.is_finite() && scale > 0.0) {
                return Err(reader.fail("scale"));
            }
            let points = reader.count()?;
            let mut values = Vec::with_capacity(points);
            let mut previous = 0i64;
            for _ in 0..points {
                values.push(match reader.varint()? {
                    0 => None,
                    code => {
                        previous = previous
                            .checked_add(unzigzag(code - 1))
                            .ok_or_else(|| reader.fail("value"))?;
                        Some(previous)
                    }
                });
            }
            tracks.push(Track {
                metric,
                label,
                scale,
                values,
            });
        }
        if !reader.is_empty() {
            return Err(reader.fail("trailing bytes"));
        }
        Ok(SessionSeries {
            start,
            interval_seconds,
            tracks,
        })
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::super::resolution;
    use super::*;

    /// A smooth random walk with the occasional unavailable reading, from a seed.
    fn walk(seed: u64, points: usize, start: f64, step: f64) -> Vec<Option<f64>> {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut value = start;
        (0..points)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                value += ((state % 21) as f64 - 10.0) * step;
                (!state.is_multiple_of(40)).then_some(value)
            })
            .collect()
    }

    fn three_hour_session() -> (SessionSeries, Vec<Vec<Option<f64>>>) {
        let metrics = [
            (Metric::CpuUtil, 40.0, 0.5),
            (Metric::GpuUtil, 90.0, 0.5),
            (Metric::CpuTemp, 60.0, 0.2),
            (Metric::GpuTemp, 65.0, 0.2),
            (Metric::GpuPower, 220.0, 2.0),
            (Metric::CpuClock, 4500.0, 20.0),
            (Metric::GpuClock, 2400.0, 15.0),
            (Metric::MemUsed, 12e9, 4e6),
            (Metric::GpuMemUsed, 7e9, 3e6),
            (Metric::ProcessCpu, 30.0, 0.4),
            (Metric::ProcessMem, 5e9, 2e6),
            (Metric::DiskRead, 5e6, 3e5),
        ];
        let readings: Vec<_> = metrics
            .iter()
            .enumerate()
            .map(|(seed, (_, start, step))| walk(seed as u64 + 1, 3 * 360, *start, *step))
            .collect();
        let tracks = metrics
            .iter()
            .zip(&readings)
            .map(|((metric, _, _), readings)| Track::new(*metric, None, readings))
            .collect();
        (
            SessionSeries {
                start: datetime!(2026-03-02 20:00 UTC),
                interval_seconds: 10,
                tracks,
            },
            readings,
        )
    }

    /// Catches a session series that grows past about a byte a point, or comes back changed.
    #[test]
    fn a_three_hour_session_is_compact_and_reads_back_within_its_resolution() {
        let (series, readings) = three_hour_session();
        let points: usize = series.tracks.iter().map(|track| track.values.len()).sum();
        assert_eq!(points, 12 * 1080);

        let bytes = series.encode().unwrap();

        // The JSON of the same series, which a plain `Vec<f64>` per metric would resemble, is far larger.
        let json = serde_json::to_vec(&series).unwrap().len();
        println!(
            "3 h session, 12 metrics: {points} points, {} bytes stored, {json} bytes as JSON",
            bytes.len()
        );
        assert!(
            bytes.len() < 2 * points,
            "{} bytes for {points} points",
            bytes.len()
        );
        assert!(json > 3 * bytes.len());

        let back = SessionSeries::decode(&bytes).unwrap();
        assert_eq!(back, series);
        for (track, readings) in back.tracks.iter().zip(&readings) {
            for (index, reading) in readings.iter().enumerate() {
                match (track.reading(index), reading) {
                    (None, None) => {}
                    (Some(stored), Some(original)) => {
                        let half_step = resolution(track.metric) / 2.0;
                        assert!(
                            (stored - original).abs() <= half_step + 1e-9,
                            "{:?} point {index}",
                            track.metric
                        );
                    }
                    other => panic!(
                        "{:?} point {index}: availability changed: {other:?}",
                        track.metric
                    ),
                }
            }
        }
    }

    /// Catches a truncated or padded series accepted as whole.
    #[test]
    fn damaged_bytes_are_refused() {
        let mut series = three_hour_session().0;
        series.tracks.truncate(2);
        series.tracks[0].label = Some("GPU 0".to_owned());
        series.tracks[1].values = vec![Some(-5), None, Some(0), Some(LIMIT), Some(-LIMIT), None];
        let bytes = series.encode().unwrap();

        assert_eq!(
            SessionSeries::decode(&bytes).unwrap(),
            series,
            "the extremes survive"
        );
        // Every shorter prefix is damage, and none of them may panic or be accepted.
        for length in 0..bytes.len() {
            assert!(
                SessionSeries::decode(&bytes[..length]).is_err(),
                "a prefix of {length} bytes was accepted"
            );
        }
        let mut padded = bytes.clone();
        padded.push(0);
        assert!(SessionSeries::decode(&padded).is_err());
    }
}
