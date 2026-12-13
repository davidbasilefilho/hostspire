//! From what the collector produces to what the store keeps.

use crate::collect::{self, grid};
use crate::model::Metric;
use crate::store::{SessionDetail, SessionRecord, SessionSeries, Track};

/// The record of a session that is over, as the store keeps it: the model's session, the stable
/// identity of the program, the foreground time, the versions that surrounded it and its series.
#[must_use]
pub(super) fn session_record(record: &collect::SessionRecord) -> SessionRecord {
    detailed(record, series(&record.series, record.series_seconds))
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

/// The period of a series in whole seconds, which is what the store keeps: a period that is not a
/// time, or is shorter than a second, counts as one second.
fn whole_interval(seconds: f64) -> u32 {
    if seconds.is_finite() && seconds >= 1.0 {
        seconds.round() as u32
    } else {
        1
    }
}

/// The points of a session as one track per metric on a regular grid of `seconds`, with a gap where
/// a metric had no reading in a period. The tracker has already merged the points of a session that
/// outgrew [`grid::MOST_POINTS`] and says the period they are on, so the grid here is its grid and
/// nothing is merged twice; a point past the bound, which no tracker makes, is left out.
fn series(points: &[collect::SeriesPoint], seconds: f64) -> Option<SessionSeries> {
    let first = points.first()?.at;
    let interval = whole_interval(seconds);
    let mut columns: Vec<(Metric, Option<String>, Vec<Option<f64>>)> = Vec::new();
    for point in points {
        let Some(index) = grid::cell_of(first, point.at, f64::from(interval))
            .filter(|index| *index < grid::MOST_POINTS)
        else {
            continue;
        };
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
    Some(SessionSeries {
        start: first,
        interval_seconds: interval,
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
        let series = series(&points, 10.0).expect("a series");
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

    // Mistake caught: points that the tracker merged being laid on a ten second grid, which
    // stretches a session of days to twice its length and puts every reading in the wrong place,
    // or a stored period that is not the one the points are on.
    #[test]
    fn points_that_were_merged_keep_the_period_they_are_on() {
        let points = [
            point(0, Some(10.0), None),
            point(20, Some(20.0), None),
            point(60, Some(40.0), None),
        ];

        let series = series(&points, 20.0).expect("a series");

        assert_eq!(series.interval_seconds, 20);
        let track = &series.tracks[0];
        assert_eq!(
            (0..4).map(|index| track.reading(index)).collect::<Vec<_>>(),
            vec![Some(10.0), Some(20.0), None, Some(40.0)]
        );
    }
}
