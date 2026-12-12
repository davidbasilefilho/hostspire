//! From what the collector produces to what the store keeps.

use crate::collect;
use crate::model::Metric;
use crate::store::{SessionDetail, SessionRecord, SessionSeries, Track};

/// The seconds between two points of a session series, which the tracker sets at 10 by default
/// and the configuration does not change.
const SERIES_SECONDS: u32 = 10;

/// The most points a series can hold, so that a clock that jumped cannot make one huge.
const MOST_POINTS: usize = 2_000_000;

/// The record of a session as the store keeps it: the model's session, the stable identity of the
/// program, the foreground time, the versions that surrounded it and its series.
#[must_use]
pub(super) fn session_record(record: &collect::SessionRecord) -> SessionRecord {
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
        series: series(&record.series),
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
/// had no reading in a period.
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
            let column = match position {
                Some(position) => &mut columns[position].2,
                None => {
                    columns.push((value.metric, value.label.clone(), Vec::new()));
                    &mut columns[columns.len() - 1].2
                }
            };
            if column.len() <= index {
                column.resize(index + 1, None);
            }
            column[index] = Some(value.value);
        }
    }
    Some(SessionSeries {
        start: first,
        interval_seconds: SERIES_SECONDS,
        tracks: columns
            .into_iter()
            .map(|(metric, label, readings)| Track::new(metric, label, &readings))
            .collect(),
    })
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
}
