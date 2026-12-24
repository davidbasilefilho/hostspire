//! Walking everything stored over a period.

use std::ops::ControlFlow;

use time::Duration;

use super::common::{TempDir, at, open, reading, record, sample};
use super::model::{
    Activity, ActivityKind, Event, EventKind, Inventory, Metric, SeriesStats, Session,
    SessionOutcome, Severity, Stats, Uuid,
};
use super::store::{Period, ReadFilter, SessionRecord, SessionSeries, Store, Stored, Track};

fn whole_day() -> Period {
    Period::new(at(0, 0, 0), at(24, 0, 0)).unwrap()
}

fn walk(store: &Store, filter: &ReadFilter) -> Vec<Stored> {
    let mut items = Vec::new();
    store
        .read(whole_day(), filter, |item| {
            items.push(item);
            ControlFlow::Continue(())
        })
        .unwrap();
    items
}

/// Two metrics, one reading every 20 seconds for ten minutes, in each of the hours given.
fn record_readings(store: &mut Store, hours: &[i64]) {
    let mut samples = Vec::new();
    for hour in hours {
        for tick in 0..30_i64 {
            samples.push(sample(
                at(*hour, 0, 0) + Duration::seconds(20 * tick),
                vec![
                    reading(Metric::CpuUtil, None, 10.0 + tick as f64),
                    reading(Metric::CpuCoreUtil, Some("0"), 2.0 * tick as f64),
                ],
            ));
        }
    }
    store.record_samples(&samples).unwrap();
}

/// Checks the readings and minutes of a walk, series by series, against what the queries answer.
fn assert_agrees_with_the_queries(store: &Store, items: &[Stored]) {
    let mut readings = 0;
    let mut minutes = 0;
    for (wanted, label) in [(Metric::CpuUtil, None), (Metric::CpuCoreUtil, Some("0"))] {
        let walked_readings: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                Stored::Reading {
                    metric,
                    label: found,
                    at,
                    value,
                } if *metric == wanted && found.as_deref() == label => Some((*at, *value)),
                _ => None,
            })
            .collect();
        let asked: Vec<_> = store
            .samples(wanted, label, whole_day())
            .unwrap()
            .into_iter()
            .map(|point| (point.at, point.value))
            .collect();
        assert_eq!(walked_readings, asked, "{wanted:?} readings");

        let walked_minutes: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                Stored::Minute {
                    metric,
                    label: found,
                    minute,
                    stats,
                } if *metric == wanted && found.as_deref() == label => Some((*minute, *stats)),
                _ => None,
            })
            .collect();
        let asked: Vec<_> = store
            .series_buckets(wanted, label, whole_day(), Duration::minutes(1))
            .unwrap()
            .into_iter()
            .map(|bucket| (bucket.start, bucket.stats))
            .collect();
        assert_eq!(walked_minutes, asked, "{wanted:?} minutes");
        readings += walked_readings.len();
        minutes += walked_minutes.len();
    }
    // Two hours of ten minutes at three readings a minute, for two series.
    assert_eq!((readings, minutes), (120, 40));
}

/// Catches a walk that depends on whether packing ran, that disagrees with the queries, or that
/// loses or repeats a reading or a minute where blocks and recent ticks meet; and one that needs
/// the writer.
#[test]
#[cfg_attr(miri, ignore)]
fn the_walk_agrees_with_the_queries_whether_or_not_the_readings_are_packed() {
    let dir = TempDir::new("read-agree");
    let mut store = open(&dir);
    record_readings(&mut store, &[1, 3]);

    // Hour 1 is packed, hour 3 is still in recent ticks.
    store.pack(at(2, 0, 0)).unwrap();
    let mixed = walk(&store, &ReadFilter::default());
    assert_agrees_with_the_queries(&store, &mixed);

    store.pack(at(10, 0, 0)).unwrap();
    let packed = walk(&store, &ReadFilter::default());
    assert_agrees_with_the_queries(&store, &packed);

    let reader = Store::open_read_only(dir.db()).unwrap();
    assert_eq!(walk(&reader, &ReadFilter::default()), packed);
}

fn session(id: u128, program: &str) -> SessionRecord {
    let stat = |metric| SeriesStats {
        metric,
        label: None,
        stats: Stats::of(1.0),
        p05: None,
        p95: None,
        foreground: None,
    };
    let mut record = record(Session {
        id: Uuid::from_u128(id),
        activity: Activity {
            kind: ActivityKind::Game,
            name: "Example Game".to_owned(),
            executable: program.to_owned(),
            project: None,
        },
        started_at: at(1, 0, 0) + Duration::minutes(id as i64),
        ended_at: Some(at(1, 30, 0)),
        outcome: SessionOutcome::Ended,
        stats: vec![stat(Metric::CpuUtil), stat(Metric::GpuUtil)],
    });
    record.detail.program = program.to_owned();
    record.detail.series = Some(SessionSeries {
        start: at(1, 0, 0),
        interval_seconds: 10,
        tracks: vec![
            Track::new(Metric::CpuUtil, None, &[Some(1.0), Some(2.0)]),
            Track::new(Metric::GpuUtil, None, &[Some(3.0), None]),
        ],
    });
    record
}

fn event(key: &str, session: Option<Uuid>) -> Event {
    Event {
        key: key.to_owned(),
        at: at(1, 20, 0),
        kind: EventKind::AppCrash,
        severity: Severity::Error,
        source: "test".to_owned(),
        summary: "crashed".to_owned(),
        executable: None,
        session,
    }
}

/// What a walk handed out, in a form a table can compare.
#[derive(Debug, PartialEq)]
struct Handed {
    readings: usize,
    minutes: usize,
    /// For each session: its id, and the metrics of its series and of its statistics.
    sessions: Vec<(u128, Vec<Metric>, Vec<Metric>)>,
    events: Vec<String>,
    inventories: usize,
}

fn handed(items: &[Stored]) -> Handed {
    let mut handed = Handed {
        readings: 0,
        minutes: 0,
        sessions: Vec::new(),
        events: Vec::new(),
        inventories: 0,
    };
    for item in items {
        match item {
            Stored::Reading { .. } => handed.readings += 1,
            Stored::Minute { .. } => handed.minutes += 1,
            Stored::Session(record) => handed.sessions.push((
                record.session.id.as_u128(),
                record
                    .detail
                    .series
                    .as_ref()
                    .map_or_else(Vec::new, |series| {
                        series.tracks.iter().map(|track| track.metric).collect()
                    }),
                record
                    .session
                    .stats
                    .iter()
                    .map(|stats| stats.metric)
                    .collect(),
            )),
            Stored::Event(event) => handed.events.push(event.key.clone()),
            Stored::Inventory { .. } => handed.inventories += 1,
        }
    }
    handed
}

/// Catches a filter that leaves in what it must take out, takes out what it must keep, or cuts a
/// session's series when only the program was asked for.
#[test]
#[cfg_attr(miri, ignore)]
fn a_filter_keeps_only_what_it_applies_to() {
    let dir = TempDir::new("read-filter");
    let mut store = open(&dir);
    record_readings(&mut store, &[1]);
    store.record_session(&session(1, "game:1")).unwrap();
    store.record_session(&session(2, "game:2")).unwrap();
    store
        .record_events(
            &[
                event("tied", Some(Uuid::from_u128(1))),
                event("alone", None),
            ],
            None,
        )
        .unwrap();
    store
        .record_inventory(at(1, 0, 5), &Inventory::default())
        .unwrap();

    let both = vec![Metric::CpuUtil, Metric::GpuUtil];
    let cpu = vec![Metric::CpuUtil];
    let everything = ReadFilter::default();
    let one_metric = ReadFilter {
        metric: Some(Metric::CpuUtil),
        ..ReadFilter::default()
    };
    let one_program = ReadFilter {
        program: Some("game:1".to_owned()),
        ..ReadFilter::default()
    };
    let both_filters = ReadFilter {
        metric: Some(Metric::CpuUtil),
        program: Some("game:1".to_owned()),
    };

    let cases = [
        (
            everything,
            Handed {
                readings: 60,
                minutes: 20,
                sessions: vec![(1, both.clone(), both.clone()), (2, both.clone(), both)],
                events: vec!["alone".to_owned(), "tied".to_owned()],
                inventories: 1,
            },
        ),
        (
            one_metric,
            Handed {
                readings: 30,
                minutes: 10,
                sessions: vec![(1, cpu.clone(), cpu.clone()), (2, cpu.clone(), cpu.clone())],
                events: Vec::new(),
                inventories: 0,
            },
        ),
        (
            one_program,
            Handed {
                readings: 0,
                minutes: 0,
                sessions: vec![(
                    1,
                    vec![Metric::CpuUtil, Metric::GpuUtil],
                    vec![Metric::CpuUtil, Metric::GpuUtil],
                )],
                events: vec!["tied".to_owned()],
                inventories: 0,
            },
        ),
        (
            both_filters,
            Handed {
                readings: 0,
                minutes: 0,
                sessions: vec![(1, cpu.clone(), cpu)],
                events: Vec::new(),
                inventories: 0,
            },
        ),
    ];
    for (filter, expected) in cases {
        assert_eq!(handed(&walk(&store, &filter)), expected, "{filter:?}");
    }
}

/// Catches a walk that goes on after the caller said stop, which would make cancelling an export
/// read the whole database anyway.
#[test]
#[cfg_attr(miri, ignore)]
fn the_walk_stops_when_the_caller_has_had_enough() {
    let dir = TempDir::new("read-stop");
    let mut store = open(&dir);
    record_readings(&mut store, &[1]);
    store.record_session(&session(1, "game:1")).unwrap();

    let mut seen = Vec::new();
    store
        .read(whole_day(), &ReadFilter::default(), |item| {
            seen.push(item);
            if seen.len() == 5 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap();

    assert_eq!(seen.len(), 5);
    assert!(
        seen.iter()
            .all(|item| matches!(item, Stored::Reading { .. })),
        "the readings come first, and nothing after the fifth"
    );
}

/// Catches an item whose JSON differs from the synced files: a tag that overwrites a field (events
/// have a `kind` of their own), steps instead of real units, a time that is not ISO 8601, a label
/// written when there is none, or a session that comes without its detail or its series.
#[test]
#[cfg_attr(miri, ignore)]
fn the_items_are_written_in_the_names_and_units_of_the_synced_files() {
    let dir = TempDir::new("read-json");
    let mut store = open(&dir);
    store
        .record_samples(&[sample(
            at(1, 0, 0),
            vec![reading(Metric::CpuUtil, None, 10.0)],
        )])
        .unwrap();
    store.record_session(&session(1, "game:1")).unwrap();
    store
        .record_events(&[event("tied", Some(Uuid::from_u128(1)))], None)
        .unwrap();
    store
        .record_inventory(at(1, 0, 5), &Inventory::default())
        .unwrap();

    let items: Vec<serde_json::Value> = walk(&store, &ReadFilter::default())
        .iter()
        .map(|item| serde_json::to_value(item).unwrap())
        .collect();
    assert_eq!(items.len(), 5);

    assert_eq!(
        items[0],
        serde_json::json!({
            "item": "reading", "metric": "cpu.util", "at": "2026-03-02T01:00:00Z", "value": 10.0
        })
    );
    assert_eq!(items[1]["item"], "minute");
    assert_eq!(items[1]["minute"], "2026-03-02T01:00:00Z");
    assert_eq!(
        items[1]["stats"],
        serde_json::to_value(Stats::of(10.0)).unwrap()
    );

    let session = &items[2];
    assert_eq!(session["item"], "session");
    assert_eq!(session["id"], "00000000-0000-0000-0000-000000000001");
    assert_eq!(session["program"], "game:1");
    assert_eq!(session["series"]["start"], "2026-03-02T01:00:00Z");
    assert_eq!(
        session["series"]["tracks"][1],
        serde_json::json!({"metric": "gpu.util", "values": [3.0, null]})
    );

    let event = &items[3];
    assert_eq!(event["item"], "event");
    assert_eq!(
        event["kind"],
        serde_json::to_value(EventKind::AppCrash).unwrap()
    );

    assert_eq!(
        items[4],
        serde_json::json!({
            "item": "inventory",
            "at": "2026-03-02T01:00:05Z",
            "inventory": serde_json::to_value(Inventory::default()).unwrap()
        })
    );
}
