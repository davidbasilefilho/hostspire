//! From what the collector produces to what the store keeps.

use crate::collect;
use crate::model::Metric;
use crate::store::{SessionDetail, SessionRecord, SessionSeries, Track};

/// The seconds between two points of a session series, which the tracker sets at 10 by default
/// and the configuration does not change.
const SERIES_SECONDS: u32 = 10;

/// The most points a series can hold, so that a clock that jumped cannot make one huge.
const MOST_POINTS: usize = 2_000_000;

/// The most points that one metric of a stored series keeps. A session that is longer has its
/// neighbouring points merged, so that a session of days costs what a session of hours does.
const MOST_TRACK_POINTS: usize = 20_000;

/// The record of a session that is over, as the store keeps it: the model's session, the stable
/// identity of the program, the foreground time, the versions that surrounded it and its series.
#[must_use]
pub(super) fn session_record(record: &collect::SessionRecord) -> SessionRecord {
    detailed(record, series(&record.series))
}

/// The record of a session that goes on: as [`session_record`] but without the series, which the
/// store then leaves as it is. The series of a session is stored once, when the session closes;
/// storing it at every progress update would cost more with every minute that the session lasts.
#[must_use]
pub(super) fn progress_record(record: &collect::SessionRecord) -> SessionRecord {
    detailed(record, None)
}

fn detailed(record: &collect::SessionRecord, series: Option<SessionSeries>) -> SessionRecord {
    let detail = SessionDetail {
        program: record.program.key.clone(),
        foreground_seconds: whole_seconds(record.foreground_seconds),
        program_version: record
            .context
            .program_version
            .clone()
            .or_else(|| record.program.version.clone()),
        driver_version: record.context.driver.clone(),
        system_version: record.context.system.clone(),
        series,
    };
    SessionRecord {
        session: record.to_model(),
        detail,
    }
}

/// Seconds rounded to whole ones; a value that is not a time becomes 0.
fn whole_seconds(seconds: f64) -> u64 {
    if seconds.is_finite() && seconds > 0.0 {
        seconds.round() as u64
    } else {
        0
    }
}

/// The points of a session as one track per metric on a regular grid, with a gap where a metric
/// had no reading in a period. When a track would pass [`MOST_TRACK_POINTS`], the grid gets
/// coarser for every track alike: each point is then the mean of the readings that it stands for.
fn series(points: &[collect::SeriesPoint]) -> Option<SessionSeries> {
    let first = points.first()?.at;
    let mut columns: Vec<(Metric, Option<String>, Vec<Option<f64>>)> = Vec::new();
    for point in points {
        let elapsed = (point.at - first).as_seconds_f64() / f64::from(SERIES_SECONDS);
        if !elapsed.is_finite() || elapsed < 0.0 {
            continue;
        }
        let index = elapsed.round() as usize;
        if index >= MOST_POINTS {
            continue;
        }
        for value in &point.values {
            let position = columns
                .iter()
                .position(|(metric, label, _)| *metric == value.metric && *label == value.label);
            let position = position.unwrap_or_else(|| {
                columns.push((value.metric, value.label.clone(), Vec::new()));
                columns.len() - 1
            });
            let column = &mut columns[position].2;
            if column.len() <= index {
                column.resize(index + 1, None);
            }
            column[index] = Some(value.value);
        }
    }
    let longest = columns
        .iter()
        .map(|(_, _, readings)| readings.len())
        .max()
        .unwrap_or(0);
    let merged = longest.div_ceil(MOST_TRACK_POINTS).max(1);
    let seconds = SERIES_SECONDS.saturating_mul(u32::try_from(merged).unwrap_or(u32::MAX));
    Some(SessionSeries {
        start: first,
        interval_seconds: seconds,
        tracks: columns
            .into_iter()
            .map(|(metric, label, readings)| Track::new(metric, label, &coarser(&readings, merged)))
            .collect(),
    })
}

/// `readings` with every `merged` neighbours replaced by their mean, or by a gap when none of them
/// had a reading.
fn coarser(readings: &[Option<f64>], merged: usize) -> Vec<Option<f64>> {
    if merged <= 1 {
        return readings.to_vec();
    }
    readings
        .chunks(merged)
        .map(|group| {
            let present: Vec<f64> = group.iter().flatten().copied().collect();
            (!present.is_empty()).then(|| present.iter().sum::<f64>() / present.len() as f64)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;
    use crate::collect::{SeriesPoint, SeriesValue};

    fn point(seconds: i64, cpu: Option<f64>, gpu: Option<f64>) -> SeriesPoint {
        let mut values = Vec::new();
        if let Some(value) = cpu {
            values.push(SeriesValue {
                metric: Metric::CpuUtil,
                label: None,
                value,
            });
        }
        if let Some(value) = gpu {
            values.push(SeriesValue {
                metric: Metric::GpuUtil,
                label: None,
                value,
            });
        }
        SeriesPoint {
            at: datetime!(2026-03-02 12:00 UTC) + time::Duration::seconds(seconds),
            values,
        }
    }

    // Mistake caught: a metric that missed a period shifting every later reading one place
    // left (readings attached to the wrong time), or a gap in time being squeezed out of the
    // series.
    #[test]
    fn a_series_keeps_each_reading_at_its_time_with_gaps_where_there_was_none() {
        let points = [
            point(10, Some(10.0), Some(1.0)),
            point(20, Some(20.0), None),
            point(50, Some(50.0), Some(5.0)),
        ];
        let series = series(&points).expect("a series");
        assert_eq!(series.start, points[0].at);
        assert_eq!(series.interval_seconds, 10);
        let track = |metric: Metric| {
            let track = series
                .tracks
                .iter()
                .find(|track| track.metric == metric)
                .expect("a track");
            (0..5).map(|index| track.reading(index)).collect::<Vec<_>>()
        };
        assert_eq!(
            track(Metric::CpuUtil),
            vec![Some(10.0), Some(20.0), None, None, Some(50.0)]
        );
        assert_eq!(
            track(Metric::GpuUtil),
            vec![Some(1.0), None, None, None, Some(5.0)]
        );
    }

    // Mistake caught: the series of a session of days growing with its length, which makes each
    // storing cost more than the one before, or a merge that shifts the readings in time or turns
    // a gap into a zero.
    #[test]
    fn a_long_session_keeps_at_most_twenty_thousand_points_that_are_means_of_neighbours() {
        let points: Vec<SeriesPoint> = (0..45_000_i64)
            .map(|index| {
                // A gap in every third period of the second metric, and a repeating cpu value.
                let gpu = (index % 3 != 0).then_some(50.0);
                point(index * 10, Some((index % 3) as f64 * 30.0), gpu)
            })
            .collect();

        let series = series(&points).expect("a series");

        assert_eq!(series.interval_seconds, 30, "three points are one");
        let track = |metric: Metric| {
            series
                .tracks
                .iter()
                .find(|track| track.metric == metric)
                .expect("a track")
        };
        assert_eq!(track(Metric::CpuUtil).values.len(), 15_000);
        assert_eq!(track(Metric::CpuUtil).reading(0), Some(30.0));
        assert_eq!(track(Metric::CpuUtil).reading(14_999), Some(30.0));
        assert_eq!(track(Metric::GpuUtil).reading(7), Some(50.0));
    }
}
