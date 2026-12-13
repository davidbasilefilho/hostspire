//! The grid that the series of a session lies on, and the bound that keeps it small.
//!
//! A series has one point for each period of `seconds` (ten by default), and a period is a cell of
//! a grid that starts at the first point: the cell of a point is the number of periods between the
//! first point and it, rounded. Left alone, a session of weeks would keep a point every ten
//! seconds for ever, in memory and in every copy of the session. So when a point falls past
//! [`MOST_POINTS`] cells, every two neighbouring cells become one and the period doubles: a session
//! of days costs what a session of hours does, and the start and the shape of the whole session
//! stay. The store lays the points of a closed session on the same grid with [`cell_of`], so one
//! rule decides where a point is.

use std::collections::BTreeMap;

use time::OffsetDateTime;

use crate::collect::session::{SeriesPoint, SeriesValue};
use crate::model::Metric;

/// The most cells that the series of a session spans, which is the most points of one metric.
pub(crate) const MOST_POINTS: usize = 20_000;

/// A moment as far from the first as a date can hold, in seconds, which keeps a sum with it from
/// overflowing.
const MOST_SECONDS: f64 = 3.0e11;

/// The cell of the point at `at` on the grid that starts at `first` and has one every `seconds`,
/// and `None` for a point before the first or for a period that is not a time.
pub(crate) fn cell_of(first: OffsetDateTime, at: OffsetDateTime, seconds: f64) -> Option<usize> {
    let cells = (at - first).as_seconds_f64() / seconds;
    (cells.is_finite() && cells >= 0.0).then(|| cells.round() as usize)
}

/// When cell number `cell` of the grid that starts at `first` ends, and `None` for a time that no
/// date can hold.
fn time_of(first: OffsetDateTime, cell: usize, seconds: f64) -> Option<OffsetDateTime> {
    let offset = cell as f64 * seconds;
    if !offset.is_finite() || offset > MOST_SECONDS {
        return None;
    }
    first.checked_add(time::Duration::seconds_f64(offset))
}

/// Merges neighbouring cells until the last point falls within [`MOST_POINTS`]: every two cells
/// become one, with the mean of the readings that were in them, and `seconds` doubles with each
/// merge. A metric that had no reading in either cell stays a gap. Points that are within the
/// bound are left as they are.
pub(crate) fn bound(points: &mut Vec<SeriesPoint>, seconds: &mut f64) {
    let Some(first) = points.first().map(|point| point.at) else {
        return;
    };
    while points
        .last()
        .and_then(|last| cell_of(first, last.at, *seconds))
        .is_some_and(|cell| cell >= MOST_POINTS)
    {
        *points = merged(points, first, *seconds);
        *seconds *= 2.0;
    }
}

/// `points` with every two neighbouring cells of the grid of `seconds` made one, on the grid of
/// twice that period.
fn merged(points: &[SeriesPoint], first: OffsetDateTime, seconds: f64) -> Vec<SeriesPoint> {
    type Sums = BTreeMap<(Metric, Option<String>), (f64, u32)>;
    let mut cells: BTreeMap<usize, Sums> = BTreeMap::new();
    for point in points {
        let Some(cell) = cell_of(first, point.at, seconds) else {
            continue;
        };
        // A period without readings is still a cell, so that it stays a gap.
        let sums = cells.entry(cell / 2).or_default();
        for value in &point.values {
            let slot = sums
                .entry((value.metric, value.label.clone()))
                .or_insert((0.0, 0));
            slot.0 += value.value;
            slot.1 += 1;
        }
    }
    cells
        .into_iter()
        .filter_map(|(cell, sums)| {
            Some(SeriesPoint {
                at: time_of(first, cell, seconds * 2.0)?,
                values: sums
                    .into_iter()
                    .map(|((metric, label), (sum, count))| SeriesValue {
                        metric,
                        label,
                        value: sum / f64::from(count),
                    })
                    .collect(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    const FIRST: OffsetDateTime = datetime!(2026-03-02 12:00 UTC);

    fn value(metric: Metric, value: f64) -> SeriesValue {
        SeriesValue {
            metric,
            label: None,
            value,
        }
    }

    fn point(cell: i64, values: Vec<SeriesValue>) -> SeriesPoint {
        SeriesPoint {
            at: FIRST + time::Duration::seconds(cell * 10),
            values,
        }
    }

    fn reading(point: &SeriesPoint, metric: Metric) -> Option<f64> {
        point
            .values
            .iter()
            .find(|value| value.metric == metric)
            .map(|value| value.value)
    }

    // Mistake caught: a series merged before it has to be (a session loses its detail early), or
    // one that is allowed one point too many.
    #[test]
    fn a_series_of_the_most_points_is_left_as_it_is() {
        let points: Vec<SeriesPoint> = (0..20_000)
            .map(|cell| point(cell, vec![value(Metric::CpuUtil, cell as f64)]))
            .collect();
        let mut kept = points.clone();
        let mut seconds = 10.0;

        bound(&mut kept, &mut seconds);

        assert_eq!(seconds, 10.0);
        assert_eq!(kept, points);
    }

    // Mistake caught: readings that move in time when merged (the start of a session or the place
    // of a reading), a gap that becomes a zero, a mean taken over periods that had no reading, or a
    // series that stays above the bound after its merge.
    #[test]
    fn one_cell_past_the_bound_merges_neighbours_into_means_and_doubles_the_period() {
        let mut points: Vec<SeriesPoint> = (0..=20_000)
            .map(|cell| {
                let mut values = vec![value(Metric::CpuUtil, (cell % 2) as f64 * 20.0)];
                // The GPU read nothing from cell 4 to cell 7, so two merged cells hold nothing.
                if !(4..=7).contains(&cell) {
                    values.push(value(Metric::GpuUtil, 50.0));
                }
                point(cell, values)
            })
            .collect();
        let mut seconds = 10.0;

        bound(&mut points, &mut seconds);

        assert_eq!(seconds, 20.0);
        assert_eq!(points.len(), 10_001);
        assert_eq!(points[0].at, FIRST);
        for (index, point) in points.iter().enumerate() {
            assert_eq!(point.at, FIRST + time::Duration::seconds(index as i64 * 20));
        }
        // Cells 0 and 1 hold 0 and 20; the last cell stands alone, and holds 0.
        assert_eq!(reading(&points[0], Metric::CpuUtil), Some(10.0));
        assert_eq!(reading(&points[10_000], Metric::CpuUtil), Some(0.0));
        assert_eq!(reading(&points[1], Metric::GpuUtil), Some(50.0));
        assert_eq!(reading(&points[2], Metric::GpuUtil), None);
        assert_eq!(reading(&points[3], Metric::GpuUtil), None);
        assert_eq!(reading(&points[4], Metric::GpuUtil), Some(50.0));
    }

    // Mistake caught: a clock that jumped forward leaving the series as long as the jump, or a
    // merge that does not repeat until the series fits.
    #[test]
    fn a_jump_in_time_merges_as_often_as_it_takes_to_fit() {
        let mut points = vec![
            point(0, vec![value(Metric::CpuUtil, 10.0)]),
            point(70_000, vec![value(Metric::CpuUtil, 30.0)]),
        ];
        let mut seconds = 10.0;

        bound(&mut points, &mut seconds);

        assert_eq!(seconds, 40.0, "two merges bring cell 70 000 to cell 17 500");
        assert_eq!(points.len(), 2);
        assert_eq!(cell_of(FIRST, points[1].at, seconds), Some(17_500));
        assert_eq!(reading(&points[1], Metric::CpuUtil), Some(30.0));
    }
}
