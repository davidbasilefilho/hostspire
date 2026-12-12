//! The summary of a period and the comparison of two periods.

use super::common::{TempDir, at, open, reading, record, sample};
use super::model::{
    Activity, ActivityKind, Event, EventKind, Metric, Session, SessionOutcome, Severity, Stats,
    Uuid,
};
use super::store::{Period, StoreError};

/// Bytes are kept to a mebibyte.
const MIB: f64 = 1_048_576.0;

fn period(start: (i64, i64), end: (i64, i64)) -> Period {
    Period::new(at(start.0, start.1, 0), at(end.0, end.1, 0)).unwrap()
}

/// Catches a backwards period accepted and answered as if it were empty.
#[test]
#[cfg_attr(miri, ignore)]
fn a_period_must_end_after_it_starts() {
    assert!(matches!(
        Period::new(at(1, 0, 0), at(1, 0, 0)),
        Err(StoreError::InvalidPeriod)
    ));
    let dir = TempDir::new("period");
    let store = open(&dir);
    let backwards = Period {
        start: at(2, 0, 0),
        end: at(1, 0, 0),
    };
    assert!(matches!(
        store.summary(backwards),
        Err(StoreError::InvalidPeriod)
    ));
}

/// Catches a summary that counts minutes outside the period, or merges rollups wrongly.
#[test]
#[cfg_attr(miri, ignore)]
fn a_summary_merges_the_minute_rollups_of_the_period() {
    let dir = TempDir::new("summary");
    let mut store = open(&dir);
    store
        .record_samples(&[
            sample(
                at(1, 0, 0),
                vec![
                    reading(Metric::CpuUtil, None, 10.0),
                    reading(Metric::DiskFree, Some("C:"), 500.0 * MIB),
                ],
            ),
            sample(at(1, 0, 30), vec![reading(Metric::CpuUtil, None, 30.0)]),
            sample(at(1, 1, 0), vec![reading(Metric::CpuUtil, None, 20.0)]),
            // Outside the period asked for below.
            sample(at(1, 30, 0), vec![reading(Metric::CpuUtil, None, 90.0)]),
        ])
        .unwrap();

    let summary = store.summary(period((1, 0), (1, 2))).unwrap();

    assert_eq!(summary.minutes, 2);
    let cpu = &summary.series[0];
    assert_eq!((cpu.metric, cpu.label.as_deref()), (Metric::CpuUtil, None));
    assert_eq!(
        cpu.stats,
        Stats {
            count: 3,
            sum: 60.0,
            min: 10.0,
            max: 30.0
        }
    );
    assert_eq!(cpu.stats.mean(), 20.0);
    assert_eq!(
        cpu.p95, None,
        "a percentile does not merge, so it is absent"
    );
    let disk = &summary.series[1];
    assert_eq!(
        (disk.metric, disk.label.as_deref()),
        (Metric::DiskFree, Some("C:"))
    );
    assert_eq!(
        disk.stats,
        Stats::of(500.0 * MIB),
        "bytes are kept to the mebibyte"
    );
}

/// Catches sessions or events counted under the wrong kind, or an open session counted as time.
#[test]
#[cfg_attr(miri, ignore)]
fn a_summary_counts_sessions_and_events() {
    let dir = TempDir::new("summary-records");
    let mut store = open(&dir);
    let session = |id: u128, kind, end_minute: Option<i64>, outcome| Session {
        id: Uuid::from_u128(id),
        activity: Activity {
            kind,
            name: "x".to_owned(),
            executable: "x.exe".to_owned(),
            project: None,
        },
        started_at: at(2, 0, 0),
        ended_at: end_minute.map(|minute| at(2, minute, 0)),
        outcome,
        stats: Vec::new(),
    };
    for session in [
        session(1, ActivityKind::Game, Some(30), SessionOutcome::Ended),
        session(2, ActivityKind::Game, Some(10), SessionOutcome::Crashed),
        session(3, ActivityKind::Build, Some(5), SessionOutcome::Interrupted),
        session(4, ActivityKind::Build, None, SessionOutcome::Open),
    ] {
        store.record_session(&record(session)).unwrap();
    }
    let event = |key: &str, kind, severity| Event {
        key: key.to_owned(),
        at: at(2, 3, 0),
        kind,
        severity,
        source: "test".to_owned(),
        summary: "s".to_owned(),
        executable: None,
        session: None,
    };
    store
        .record_events(
            &[
                event("a", EventKind::AppCrash, Severity::Warning),
                event("b", EventKind::AppCrash, Severity::Critical),
                event("c", EventKind::Marker, Severity::Info),
            ],
            None,
        )
        .unwrap();

    let summary = store.summary(period((2, 0), (3, 0))).unwrap();

    let games = summary
        .sessions
        .iter()
        .find(|totals| totals.kind == ActivityKind::Game)
        .unwrap();
    assert_eq!(
        (
            games.sessions,
            games.seconds,
            games.crashed,
            games.interrupted
        ),
        (2, 2400.0, 1, 0)
    );
    let builds = summary
        .sessions
        .iter()
        .find(|totals| totals.kind == ActivityKind::Build)
        .unwrap();
    assert_eq!(
        (builds.sessions, builds.seconds, builds.interrupted),
        (2, 300.0, 1)
    );
    let crashes = summary
        .events
        .iter()
        .find(|totals| totals.kind == EventKind::AppCrash)
        .unwrap();
    assert_eq!((crashes.count, crashes.worst), (2, Severity::Critical));
    assert_eq!(summary.events.len(), 2);
    assert!(
        store
            .summary(period((5, 0), (6, 0)))
            .unwrap()
            .events
            .is_empty()
    );
}

/// Catches a series with no readings in a period reported as zero in a comparison.
#[test]
#[cfg_attr(miri, ignore)]
fn two_periods_are_compared_series_by_series_with_absent_data_kept_absent() {
    let dir = TempDir::new("compare");
    let mut store = open(&dir);
    store
        .record_samples(&[
            // Before: CPU averages 40, the GPU was not read at all.
            sample(
                at(1, 0, 0),
                vec![
                    reading(Metric::CpuTemp, None, 60.0),
                    reading(Metric::CpuUtil, None, 40.0),
                ],
            ),
            sample(
                at(1, 0, 20),
                vec![
                    reading(Metric::CpuTemp, None, 70.0),
                    reading(Metric::CpuUtil, None, 40.0),
                ],
            ),
            // After: hotter, the GPU appears, and the zero mean has no percentage.
            sample(
                at(5, 0, 0),
                vec![
                    reading(Metric::CpuTemp, None, 80.0),
                    reading(Metric::GpuTemp, None, 50.0),
                ],
            ),
            sample(at(1, 5, 0), vec![reading(Metric::CpuClock, None, 0.0)]),
            sample(at(5, 5, 0), vec![reading(Metric::CpuClock, None, 100.0)]),
        ])
        .unwrap();

    let comparison = store
        .compare(period((1, 0), (2, 0)), period((5, 0), (6, 0)))
        .unwrap();

    let change = |metric| {
        comparison
            .series
            .iter()
            .find(|change| change.metric == metric)
            .unwrap()
    };
    let temp = change(Metric::CpuTemp);
    assert_eq!(
        (temp.first, temp.second),
        (
            Some(Stats {
                count: 2,
                sum: 130.0,
                min: 60.0,
                max: 70.0
            }),
            Some(Stats::of(80.0))
        )
    );
    assert_eq!(temp.mean_change, Some(15.0));
    assert!((temp.mean_change_percent.unwrap() - 15.0 / 65.0 * 100.0).abs() < 1e-9);
    let util = change(Metric::CpuUtil);
    assert_eq!(
        (util.second, util.mean_change, util.mean_change_percent),
        (None, None, None)
    );
    let gpu = change(Metric::GpuTemp);
    assert_eq!((gpu.first, gpu.mean_change), (None, None));
    let clock = change(Metric::CpuClock);
    assert_eq!(clock.mean_change, Some(100.0));
    assert_eq!(
        clock.mean_change_percent, None,
        "a percentage of zero is undefined"
    );
    assert_eq!(comparison.first.period, period((1, 0), (2, 0)));
}
