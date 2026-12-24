//! The history of one program: its time, its sessions, the trend of a metric and the comparison of sessions.

use time::Duration;

use super::common::{TempDir, at, open, reading, sample};
use super::model::{
    Activity, ActivityKind, Metric, OffsetDateTime, SeriesStats, Session, SessionOutcome, Stats,
    Uuid,
};
use super::store::{
    Period, RetentionPolicy, Selection, SessionDetail, SessionRecord, SessionSeries, Track,
};

const GAME: &str = "game:100";

fn period(start_hour: i64, end_hour: i64) -> Period {
    Period::new(at(start_hour, 0, 0), at(end_hour, 0, 0)).unwrap()
}

/// Mean and count of the GPU utilisation of a session; the sum follows from them.
fn gpu(count: u64, mean: f64) -> Vec<SeriesStats> {
    let stats = Stats {
        count,
        sum: mean * count as f64,
        min: mean - 5.0,
        max: mean + 5.0,
    };
    vec![SeriesStats {
        metric: Metric::GpuUtil,
        label: None,
        stats,
        p05: None,
        p95: None,
        foreground: None,
    }]
}

struct Play {
    id: u128,
    program: &'static str,
    start: OffsetDateTime,
    end: Option<OffsetDateTime>,
    foreground: u64,
    program_version: &'static str,
    driver: &'static str,
    stats: Vec<SeriesStats>,
}

impl Play {
    fn new(id: u128, start: OffsetDateTime, end: Option<OffsetDateTime>) -> Play {
        Play {
            id,
            program: GAME,
            start,
            end,
            foreground: 0,
            program_version: "1.0",
            driver: "551",
            stats: Vec::new(),
        }
    }

    fn record(self) -> SessionRecord {
        SessionRecord {
            session: Session {
                id: Uuid::from_u128(self.id),
                activity: Activity {
                    kind: ActivityKind::Game,
                    name: "Example Game".to_owned(),
                    executable: "example-game.exe".to_owned(),
                    project: None,
                },
                started_at: self.start,
                ended_at: self.end,
                outcome: if self.end.is_some() {
                    SessionOutcome::Ended
                } else {
                    SessionOutcome::Open
                },
                stats: self.stats,
            },
            detail: SessionDetail {
                foreground_seconds: self.foreground,
                program_version: Some(self.program_version.to_owned()),
                driver_version: Some(self.driver.to_owned()),
                system_version: Some("1".to_owned()),
                ..SessionDetail::new(self.program)
            },
        }
    }
}

/// Catches a session counted twice or cut at midnight, or one killed with the service lasting until the restart.
#[test]
#[cfg_attr(miri, ignore)]
fn the_time_of_a_program_adds_up_across_midnight_and_a_restart() {
    let dir = TempDir::new("history");
    let mut store = open(&dir);
    let boot = at(0, 0, 0);
    store.start_run(at(0, 0, 1), boot).unwrap();

    // Played across midnight: 1 h 30 min in total, 1 h in the foreground.
    store
        .record_session(
            &Play {
                foreground: 3600,
                ..Play::new(1, at(23, 30, 0), Some(at(25, 0, 0)))
            }
            .record(),
        )
        .unwrap();
    // Running when the service is killed; it lasted until the service was last seen alive.
    store
        .record_session(
            &Play {
                foreground: 2400,
                ..Play::new(2, at(34, 0, 0), None)
            }
            .record(),
        )
        .unwrap();
    store.heartbeat(at(35, 0, 0)).unwrap();
    store.start_run(at(36, 0, 0), boot).unwrap();
    // The program kept running through the restart, so a new session follows; still open now.
    store
        .record_session(
            &Play {
                foreground: 600,
                ..Play::new(3, at(36, 5, 0), None)
            }
            .record(),
        )
        .unwrap();
    store.heartbeat(at(36, 35, 0)).unwrap();
    // Another program must not leak into the totals.
    let other = Play {
        program: "app:editor",
        ..Play::new(4, at(30, 0, 0), Some(at(30, 10, 0)))
    };
    store.record_session(&other.record()).unwrap();

    let all = store.program_totals(GAME, None).unwrap().unwrap();
    assert_eq!(all.sessions, 3);
    assert_eq!(
        all.seconds,
        5400.0 + 3600.0 + 1800.0,
        "the restart cut session 2 at its last heartbeat, not at the restart"
    );
    assert_eq!(all.foreground_seconds, 6600.0);
    assert_eq!(
        (all.first_started_at, all.last_started_at),
        (at(23, 30, 0), at(36, 5, 0))
    );

    // Cutting history into days neither loses nor repeats a session that crosses the cut.
    let first_day = store
        .program_totals(GAME, Some(period(0, 24)))
        .unwrap()
        .unwrap();
    let second_day = store
        .program_totals(GAME, Some(period(24, 48)))
        .unwrap()
        .unwrap();
    assert_eq!(
        (first_day.sessions, first_day.seconds),
        (1, 5400.0),
        "the midnight session stays whole in day one"
    );
    assert_eq!((second_day.sessions, second_day.seconds), (2, 5400.0));
    assert_eq!(
        first_day.foreground_seconds + second_day.foreground_seconds,
        all.foreground_seconds
    );

    let programs = store.programs(None).unwrap();
    assert_eq!(
        programs
            .iter()
            .map(|program| program.program.as_str())
            .collect::<Vec<_>>(),
        [GAME, "app:editor"]
    );
    assert_eq!(programs[0].name, "Example Game");
    assert!(
        store
            .program_totals("game:unknown", None)
            .unwrap()
            .is_none()
    );

    let sessions = store.program_sessions(GAME, None).unwrap();
    let ids: Vec<_> = sessions.iter().map(|record| record.session.id).collect();
    assert_eq!(
        ids,
        [Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3)],
        "oldest first, program only"
    );
    assert_eq!(sessions[1].session.outcome, SessionOutcome::Interrupted);
    assert_eq!(sessions[1].session.ended_at, Some(at(35, 0, 0)));
}

/// Catches the means of sessions averaged instead of their readings, or a filter that lets in other versions, drivers or programs.
#[test]
#[cfg_attr(miri, ignore)]
fn sessions_are_compared_by_period_version_and_driver_weighted_by_their_time() {
    let dir = TempDir::new("compare");
    let mut store = open(&dir);
    let sessions = [
        // Driver 551, version 1.0: a short, hot session and a long, cool one.
        Play {
            stats: gpu(60, 100.0),
            ..Play::new(1, at(1, 0, 0), Some(at(1, 10, 0)))
        },
        Play {
            stats: gpu(540, 50.0),
            ..Play::new(2, at(2, 0, 0), Some(at(2, 90, 0)))
        },
        // Driver 560, version 1.1, later: one session without the metric and one with it.
        Play {
            program_version: "1.1",
            driver: "560",
            stats: gpu(600, 90.0),
            ..Play::new(3, at(30, 0, 0), Some(at(30, 100, 0)))
        },
        Play {
            program_version: "1.1",
            driver: "560",
            ..Play::new(4, at(31, 0, 0), Some(at(31, 30, 0)))
        },
        // Driver 560 but the old version, and a different program: neither may reach any group.
        Play {
            driver: "560",
            stats: gpu(1000, 10.0),
            ..Play::new(5, at(32, 0, 0), Some(at(32, 5, 0)))
        },
        Play {
            program: "app:editor",
            stats: gpu(1000, 10.0),
            ..Play::new(6, at(3, 0, 0), Some(at(3, 5, 0)))
        },
    ];
    for play in sessions {
        store.record_session(&play.record()).unwrap();
    }
    let by = |driver: &str, version: &str| Selection {
        driver_version: Some(driver.to_owned()),
        program_version: Some(version.to_owned()),
        ..Selection::default()
    };

    let drivers = store
        .compare_sessions(
            GAME,
            Metric::GpuUtil,
            None,
            &by("551", "1.0"),
            &by("560", "1.1"),
        )
        .unwrap();

    let before = drivers.first.stats.unwrap();
    assert_eq!(
        (drivers.first.sessions, before.count, before.mean()),
        (2, 600, 55.0),
        "not the 75 of the two means"
    );
    assert_eq!(drivers.first.seconds, 600.0 + 5400.0);
    assert_eq!((before.min, before.max), (45.0, 105.0));
    let after = drivers.second.stats.unwrap();
    assert_eq!(
        (drivers.second.sessions, after.count, after.mean()),
        (2, 600, 90.0),
        "a session without the metric adds time, not readings"
    );
    assert_eq!(drivers.second.seconds, 6000.0 + 1800.0);
    assert_eq!(drivers.mean_change, Some(35.0));
    assert!((drivers.mean_change_percent.unwrap() - 35.0 / 55.0 * 100.0).abs() < 1e-9);

    // The same program over two periods: a session counts where it started.
    let early = Selection {
        period: Some(period(0, 24)),
        ..Selection::default()
    };
    let late = Selection {
        period: Some(period(24, 48)),
        ..Selection::default()
    };
    let periods = store
        .compare_sessions(GAME, Metric::GpuUtil, None, &early, &late)
        .unwrap();
    assert_eq!((periods.first.sessions, periods.second.sessions), (2, 3));
    assert_eq!(periods.first.stats.unwrap().mean(), 55.0);
    assert_eq!(periods.second.stats.unwrap().count, 1600);

    let nothing = Selection {
        driver_version: Some("999".to_owned()),
        ..Selection::default()
    };
    let missing = store
        .compare_sessions(GAME, Metric::GpuUtil, None, &early, &nothing)
        .unwrap();
    assert_eq!(
        (
            missing.second.sessions,
            missing.second.stats,
            missing.mean_change
        ),
        (0, None, None)
    );
}

/// Catches a trend out of order, or counting sessions that never measured the metric.
#[test]
#[cfg_attr(miri, ignore)]
fn a_metric_is_followed_across_the_sessions_of_a_program_oldest_first() {
    let dir = TempDir::new("trend");
    let mut store = open(&dir);
    // Recorded out of order, and one session never measured the metric.
    for play in [
        Play {
            stats: gpu(100, 70.0),
            ..Play::new(3, at(30, 0, 0), Some(at(30, 20, 0)))
        },
        Play {
            stats: gpu(100, 50.0),
            driver: "560",
            ..Play::new(1, at(2, 0, 0), Some(at(2, 20, 0)))
        },
        Play::new(2, at(10, 0, 0), Some(at(10, 20, 0))),
    ] {
        store.record_session(&play.record()).unwrap();
    }

    let trend = store
        .metric_trend(GAME, Metric::GpuUtil, None, None)
        .unwrap();

    assert_eq!(
        trend
            .iter()
            .map(|point| point.stats.mean())
            .collect::<Vec<_>>(),
        [50.0, 70.0]
    );
    assert_eq!(trend[0].driver_version.as_deref(), Some("560"));
    assert_eq!(trend[1].started_at, at(30, 0, 0));
    assert_eq!(
        store
            .metric_trend(GAME, Metric::GpuUtil, None, Some(period(20, 48)))
            .unwrap()
            .len(),
        1
    );
}

/// One three-hour session, with its series, as the collector would hand it over while it plays.
fn series_of(points: usize, value: f64) -> SessionSeries {
    let readings: Vec<_> = (0..points)
        .map(|index| Some(value + index as f64 * 0.1))
        .collect();
    SessionSeries {
        start: at(20, 0, 0),
        interval_seconds: 10,
        tracks: vec![Track::new(Metric::GpuUtil, None, &readings)],
    }
}

/// Catches a session series lost by a progress update, by a crash of the machine or deleted by
/// retention.
#[test]
#[cfg_attr(miri, ignore)]
fn the_series_of_a_session_outlives_progress_updates_and_retention() {
    let dir = TempDir::new("series");
    let mut store = open(&dir);
    let mut play = Play::new(1, at(20, 0, 0), None).record();
    play.detail.series = Some(series_of(60, 10.0));
    store.record_session(&play).unwrap();
    assert_eq!(
        store
            .session_series(Uuid::from_u128(1))
            .unwrap()
            .unwrap()
            .tracks[0]
            .values
            .len(),
        60
    );

    // Progress updates need not resend the series, and the end of the session comes with the whole one.
    play.detail.series = None;
    play.detail.foreground_seconds = 300;
    store.record_session(&play).unwrap();
    assert_eq!(
        store
            .session_series(Uuid::from_u128(1))
            .unwrap()
            .unwrap()
            .tracks[0]
            .values
            .len(),
        60
    );
    // A crash ends the session with the series that was stored last.
    store.start_run(at(20, 0, 0), at(19, 0, 0)).unwrap();
    store.start_run(at(20, 20, 0), at(20, 15, 0)).unwrap();
    let interrupted = store.session_series(Uuid::from_u128(1)).unwrap();
    assert_eq!(interrupted, Some(series_of(60, 10.0)));

    play.session.ended_at = Some(at(23, 0, 0));
    play.session.outcome = SessionOutcome::Ended;
    play.detail.series = Some(series_of(1080, 10.0));
    store.record_session(&play).unwrap();

    // Raw samples and rollups are pruned by age; a session and its series are kept. Pruning goes by
    // the readings, so a day of them stands for the time that has passed since the session.
    let years_later = at(24 * 800, 0, 0);
    let mut readings = vec![sample(
        at(24, 0, 0),
        vec![reading(Metric::CpuUtil, None, 1.0)],
    )];
    readings.extend((1..=24).map(|hour| {
        sample(
            years_later - Duration::hours(hour),
            vec![reading(Metric::CpuUtil, None, 1.0)],
        )
    }));
    store.record_samples(&readings).unwrap();
    store.pack(years_later).unwrap();
    let pruned = store
        .prune(years_later, &RetentionPolicy::default())
        .unwrap();
    assert_eq!(pruned.sample_blocks, 1, "the old reading went");

    let series = store.session_series(Uuid::from_u128(1)).unwrap().unwrap();
    assert_eq!(series, series_of(1080, 10.0));
    assert_eq!(series.time_of(1079), at(22, 59, 50));
    assert!(store.session_series(Uuid::from_u128(2)).unwrap().is_none());
    assert_eq!(
        store.program_sessions(GAME, None).unwrap()[0]
            .detail
            .foreground_seconds,
        300
    );
}
