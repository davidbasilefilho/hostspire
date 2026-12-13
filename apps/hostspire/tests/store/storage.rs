//! Opening, schema versions, raw samples, sessions, events, inventory, cursors, heartbeat and retention.

use rusqlite::Connection;
use time::Duration;

use super::common::{TempDir, at, open, reading, record, sample};
use super::model::{
    Activity, ActivityKind, Event, EventKind, Inventory, Metric, SeriesStats, Session,
    SessionOutcome, Severity, Stats, Uuid,
};
use super::store::{
    InventoryRecord, JobStatus, Lifecycle, Period, PreviousRun, RetentionPolicy, SCHEMA_VERSION,
    Store, StoreError,
};

fn pragma_text(path: &std::path::Path, name: &str) -> String {
    Connection::open(path)
        .unwrap()
        .query_row(&format!("PRAGMA {name}"), [], |row| {
            row.get::<_, rusqlite::types::Value>(0)
        })
        .map(|value| match value {
            rusqlite::types::Value::Integer(number) => number.to_string(),
            rusqlite::types::Value::Text(text) => text,
            other => format!("{other:?}"),
        })
        .unwrap()
}

fn count(path: &std::path::Path, table: &str) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

fn whole_day() -> Period {
    Period::new(at(0, 0, 0), at(24, 0, 0)).unwrap()
}

/// Catches a database of a newer version being opened, or damaged while refusing it.
#[test]
#[cfg_attr(miri, ignore)]
fn a_newer_schema_is_refused_with_a_clear_message_and_the_file_is_left_untouched() {
    let dir = TempDir::new("newer");
    {
        let conn = Connection::open(dir.db()).unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE future (x); PRAGMA user_version = {};",
            SCHEMA_VERSION + 1
        ))
        .unwrap();
    }

    let error = Store::open(dir.db())
        .err()
        .expect("a newer schema must be refused");
    assert!(
        matches!(error, StoreError::NewerSchema { found, supported } if found == SCHEMA_VERSION + 1 && supported == SCHEMA_VERSION)
    );
    let message = error.to_string();
    assert!(
        message.contains("newer") && message.contains("upgrade hostspire"),
        "{message}"
    );
    assert!(matches!(
        Store::open_read_only(dir.db()).err(),
        Some(StoreError::NewerSchema { .. })
    ));

    assert_eq!(
        pragma_text(&dir.db(), "user_version"),
        (SCHEMA_VERSION + 1).to_string()
    );
    assert_eq!(
        pragma_text(&dir.db(), "journal_mode"),
        "delete",
        "nothing was changed before refusing"
    );
    assert_eq!(count(&dir.db(), "sqlite_master"), 1);
}

/// Catches a read-only handle that migrates the database or writes to it.
#[test]
#[cfg_attr(miri, ignore)]
fn only_the_writer_migrates_and_a_reader_neither_migrates_nor_writes() {
    let dir = TempDir::new("older");
    Connection::open(dir.db())
        .unwrap()
        .execute_batch("CREATE TABLE unrelated (x);")
        .unwrap();

    assert!(matches!(
        Store::open_read_only(dir.db()).err(),
        Some(StoreError::OlderSchema { found: 0, .. })
    ));
    assert_eq!(
        pragma_text(&dir.db(), "user_version"),
        "0",
        "a reader leaves an old database alone"
    );
    drop(open(&dir));
    assert_eq!(count(&dir.db(), "unrelated"), 0, "existing tables are kept");

    let mut reader = Store::open_read_only(dir.db()).unwrap();
    assert_eq!(reader.schema_version().unwrap(), SCHEMA_VERSION);
    let write = reader.record_samples(&[sample(
        at(1, 0, 0),
        vec![reading(Metric::CpuUtil, None, 1.0)],
    )]);
    assert!(matches!(write, Err(StoreError::Database(_))));
}

/// Catches an unavailable reading stored as zero, a replayed reading stored twice, or packing and late data changing an answer.
#[test]
#[cfg_attr(miri, ignore)]
fn readings_keep_unavailable_ones_absent_ignore_duplicates_and_survive_packing_and_late_data() {
    let dir = TempDir::new("raw");
    let mut store = open(&dir);
    let batch = [
        sample(
            at(1, 0, 0),
            vec![
                reading(Metric::CpuUtil, None, 10.0),
                reading(Metric::CpuTemp, None, f64::NAN),
                reading(Metric::CpuCoreUtil, Some("0"), 20.0),
                reading(Metric::CpuCoreUtil, Some("1"), 30.0),
                reading(Metric::GpuTemp, None, f64::INFINITY),
            ],
        ),
        sample(at(1, 0, 2), vec![reading(Metric::CpuUtil, None, 12.0)]),
    ];
    let values = |store: &Store, metric, label| -> Vec<f64> {
        store
            .samples(metric, label, whole_day())
            .unwrap()
            .iter()
            .map(|point| point.value)
            .collect()
    };
    store.record_samples(&batch).unwrap();
    store.record_samples(&batch).unwrap();

    let summary = store.summary(whole_day()).unwrap();
    assert_eq!(
        values(&store, Metric::CpuUtil, None),
        [10.0, 12.0],
        "replaying a batch stores nothing"
    );
    assert_eq!(values(&store, Metric::CpuCoreUtil, Some("1")), [30.0]);
    let metrics: Vec<_> = summary
        .series
        .iter()
        .map(|series| (series.metric, series.label.clone()))
        .collect();
    assert_eq!(
        metrics,
        [
            (Metric::CpuCoreUtil, Some("0".to_owned())),
            (Metric::CpuCoreUtil, Some("1".to_owned())),
            (Metric::CpuUtil, None),
        ],
        "a reading that was unavailable leaves no series, not a zero"
    );

    // Packing moves the readings into blocks without changing any answer.
    assert_eq!(store.pack(at(3, 0, 0)).unwrap(), 1);
    assert_eq!(
        store.pack(at(3, 0, 0)).unwrap(),
        0,
        "nothing is left to pack"
    );
    assert_eq!(values(&store, Metric::CpuUtil, None), [10.0, 12.0]);
    assert_eq!(store.summary(whole_day()).unwrap(), summary);

    // Late data for the packed hour supplements its blocks; what is already there is not repeated.
    store
        .record_samples(&[sample(
            at(1, 0, 4),
            vec![reading(Metric::CpuUtil, None, 14.0)],
        )])
        .unwrap();
    store.record_samples(&batch).unwrap();
    assert_eq!(values(&store, Metric::CpuUtil, None), [10.0, 12.0, 14.0]);
    let late = store.summary(whole_day()).unwrap();
    let cpu = late
        .series
        .iter()
        .find(|series| series.metric == Metric::CpuUtil)
        .unwrap();
    assert_eq!(
        cpu.stats,
        Stats {
            count: 3,
            sum: 36.0,
            min: 10.0,
            max: 14.0
        }
    );
    assert_eq!(late.minutes, 1);
}

fn session(
    id: u128,
    kind: ActivityKind,
    start: (i64, i64),
    end: Option<(i64, i64)>,
    outcome: SessionOutcome,
) -> Session {
    Session {
        id: Uuid::from_u128(id),
        activity: Activity {
            kind,
            name: "Some game".to_owned(),
            executable: "game.exe".to_owned(),
            project: Some("proj".to_owned()),
        },
        started_at: at(start.0, start.1, 0),
        ended_at: end.map(|(h, m)| at(h, m, 0)),
        outcome,
        stats: vec![SeriesStats {
            metric: Metric::CpuUtil,
            label: None,
            stats: Stats::of(40.0),
            p95: Some(41.0),
        }],
    }
}

fn event(key: &str, at_time: time::OffsetDateTime, kind: EventKind, severity: Severity) -> Event {
    Event {
        key: key.to_owned(),
        at: at_time,
        kind,
        severity,
        source: "test".to_owned(),
        summary: "something happened".to_owned(),
        executable: Some("game.exe".to_owned()),
        session: Some(Uuid::from_u128(1)),
    }
}

/// Catches an event stored twice, or a cursor that moves without the events it stands for.
#[test]
#[cfg_attr(miri, ignore)]
fn events_are_deduplicated_by_key_and_the_cursor_advances_with_them() {
    let dir = TempDir::new("events");
    let mut store = open(&dir);
    let events = [
        event("log:1", at(5, 0, 0), EventKind::AppCrash, Severity::Error),
        event(
            "log:2",
            at(5, 1, 0),
            EventKind::GpuReset,
            Severity::Critical,
        ),
    ];
    assert_eq!(store.cursor("system-log").unwrap(), None);

    assert_eq!(
        store
            .record_events(&events, Some(("system-log", "record-2")))
            .unwrap(),
        2
    );
    assert_eq!(
        store.cursor("system-log").unwrap().as_deref(),
        Some("record-2")
    );

    // Reading the log again from an older position returns the same entries.
    let again = [
        events[0].clone(),
        event("log:3", at(5, 2, 0), EventKind::AppHang, Severity::Warning),
    ];
    assert_eq!(
        store
            .record_events(&again, Some(("system-log", "record-3")))
            .unwrap(),
        1
    );
    assert_eq!(
        store.cursor("system-log").unwrap().as_deref(),
        Some("record-3")
    );
    assert_eq!(store.events(whole_day()).unwrap().len(), 3);
    assert_eq!(
        store.events(whole_day()).unwrap()[0],
        events[0],
        "an event is read back whole"
    );
    store.set_cursor("journal", "abc").unwrap();
    assert_eq!(store.cursor("journal").unwrap().as_deref(), Some("abc"));
}

/// Catches an unchanged inventory stored again, or the one a change replaced being lost.
#[test]
#[cfg_attr(miri, ignore)]
fn inventory_history_keeps_only_changes() {
    let dir = TempDir::new("inventory");
    let mut store = open(&dir);
    let mut inventory = Inventory::default();
    inventory.os.name = "Example OS".to_owned();
    inventory.board.bios_version = Some("F10".to_owned());

    assert_eq!(
        store.record_inventory(at(1, 0, 0), &inventory).unwrap(),
        InventoryRecord::First
    );
    assert_eq!(
        store.record_inventory(at(7, 0, 0), &inventory).unwrap(),
        InventoryRecord::Unchanged
    );
    let mut updated = inventory.clone();
    updated.board.bios_version = Some("F11".to_owned());
    assert_eq!(
        store.record_inventory(at(13, 0, 0), &updated).unwrap(),
        InventoryRecord::Changed {
            previous: Box::new(inventory.clone())
        }
    );

    assert_eq!(
        store.inventory_history().unwrap(),
        [(at(1, 0, 0), inventory), (at(13, 0, 0), updated.clone())]
    );
    assert_eq!(
        store.latest_inventory().unwrap(),
        Some((at(13, 0, 0), updated))
    );
}

/// Catches a clean shutdown reported as a crash, a crash reported as clean, or sessions left open after one.
#[test]
#[cfg_attr(miri, ignore)]
fn a_clean_shutdown_is_told_from_a_killed_service_and_from_a_machine_that_went_down() {
    let dir = TempDir::new("unclean");
    let mut store = open(&dir);
    assert_eq!(
        store.start_run(at(0, 50, 0), at(0, 0, 0)).unwrap(),
        PreviousRun::First
    );
    store.finish_run(at(0, 55, 0)).unwrap();

    // A clean shutdown records no event.
    assert_eq!(
        store.start_run(at(1, 0, 0), at(0, 0, 3)).unwrap(),
        PreviousRun::Clean
    );
    assert_eq!(store.events(whole_day()).unwrap(), []);
    store
        .record_session(&record(session(
            7,
            ActivityKind::Build,
            (1, 0),
            None,
            SessionOutcome::Open,
        )))
        .unwrap();
    store.heartbeat(at(1, 0, 30)).unwrap();

    // The service is killed and starts again within the same boot.
    let previous = store.start_run(at(1, 10, 0), at(0, 0, 40)).unwrap();
    assert_eq!(
        previous,
        PreviousRun::ServiceKilled {
            last_heartbeat: at(1, 0, 30)
        }
    );

    // The machine then loses power and boots again.
    store.heartbeat(at(1, 10, 20)).unwrap();
    let previous = store.start_run(at(3, 0, 0), at(2, 59, 0)).unwrap();
    assert_eq!(
        previous,
        PreviousRun::MachineWentDown {
            last_heartbeat: at(1, 10, 20)
        }
    );

    let events = store.events(whole_day()).unwrap();
    let kinds: Vec<_> = events
        .iter()
        .map(|event| (event.kind, event.severity, event.at))
        .collect();
    assert_eq!(
        kinds,
        [
            (EventKind::UncleanShutdown, Severity::Warning, at(1, 0, 30)),
            (EventKind::UncleanShutdown, Severity::Error, at(1, 10, 20)),
        ]
    );
    let sessions = store.sessions(whole_day()).unwrap();
    assert_eq!(sessions[0].session.outcome, SessionOutcome::Interrupted);
    assert_eq!(
        sessions[0].session.ended_at,
        Some(at(1, 0, 30)),
        "it ended at the last sign of life"
    );
}

/// Catches retention deleting sessions, events or inventory, or deleting rollups together with samples.
#[test]
#[cfg_attr(miri, ignore)]
fn retention_is_configurable_and_removes_only_old_samples_and_rollups() {
    let dir = TempDir::new("retention");
    let mut store = open(&dir);
    let now = at(0, 0, 0) + Duration::days(500);
    let ages = [
        Duration::days(450),
        Duration::days(30),
        Duration::days(8),
        Duration::days(6),
        Duration::hours(1),
    ];
    for age in ages {
        store
            .record_samples(&[sample(now - age, vec![reading(Metric::CpuUtil, None, 5.0)])])
            .unwrap();
    }
    store
        .record_session(&record(session(
            1,
            ActivityKind::App,
            (0, 0),
            Some((0, 10)),
            SessionOutcome::Ended,
        )))
        .unwrap();
    store
        .record_events(
            &[event("k", at(0, 5, 0), EventKind::Marker, Severity::Info)],
            None,
        )
        .unwrap();
    store
        .record_inventory(at(0, 1, 0), &Inventory::default())
        .unwrap();
    store.pack(now).unwrap();
    let ever = Period::new(now - Duration::days(600), now + Duration::days(1)).unwrap();
    let kept = |store: &Store| {
        let raw = store.samples(Metric::CpuUtil, None, ever).unwrap().len();
        (raw, store.summary(ever).unwrap().minutes)
    };
    assert_eq!(kept(&store), (5, 5));

    let defaults = RetentionPolicy::default();
    assert_eq!(
        (defaults.raw, defaults.rollups),
        (Duration::days(7), Duration::days(400))
    );
    let report = store.prune(now, &defaults).unwrap();
    assert_eq!((report.sample_blocks, report.rollup_blocks), (3, 1));
    assert_eq!(kept(&store), (2, 4));
    // Nothing synchronises here, so only this keeps what waits for it from growing for ever.
    assert_eq!(count(&dir.db(), "rollup_pending"), 4);

    let custom = RetentionPolicy {
        raw: Duration::hours(2),
        rollups: Duration::days(7),
    };
    let report = store.prune(now, &custom).unwrap();
    assert_eq!((report.sample_blocks, report.rollup_blocks), (1, 2));
    assert_eq!(kept(&store), (1, 2));

    assert_eq!(count(&dir.db(), "session"), 1);
    assert_eq!(count(&dir.db(), "event"), 1);
    assert_eq!(count(&dir.db(), "inventory"), 1);
    assert_eq!(
        store.prune(now, &custom).unwrap(),
        Default::default(),
        "nothing is left to prune"
    );
}

/// Catches a state stored under a name that `status`, `--json` or the logs do not use, a job report that
/// adds a row instead of replacing the last one, or a reader that cannot see what the service stored.
#[test]
#[cfg_attr(miri, ignore)]
fn the_state_of_the_service_and_its_jobs_is_stored_under_the_life_cycle_names() {
    let dir = TempDir::new("lifecycle");
    let mut store = open(&dir);
    let reader = Store::open_read_only(dir.db()).unwrap();
    assert_eq!(
        reader.state().unwrap(),
        None,
        "a database no service has used has no state"
    );

    store.start_run(at(1, 0, 0), at(0, 0, 0)).unwrap();
    assert_eq!(
        reader.state().unwrap(),
        Some((Lifecycle::Starting, at(1, 0, 0)))
    );
    for (state, name) in [
        (Lifecycle::Running, "running"),
        (Lifecycle::Degraded, "degraded"),
        (Lifecycle::Stopping, "stopping"),
    ] {
        store.set_state(state, at(1, 5, 0)).unwrap();
        assert_eq!(reader.state().unwrap(), Some((state, at(1, 5, 0))));
        let stored: String = Connection::open(dir.db())
            .unwrap()
            .query_row("SELECT value FROM meta WHERE key = 'state'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(stored, name);
    }
    store.finish_run(at(1, 6, 0)).unwrap();
    assert_eq!(
        reader.state().unwrap(),
        Some((Lifecycle::Stopped, at(1, 6, 0)))
    );
    assert_eq!(reader.heartbeat_at().unwrap(), Some(at(1, 6, 0)));

    let job = |name: &str, state, failures, error: Option<&str>| JobStatus {
        name: name.to_owned(),
        state,
        since: at(2, 0, 0),
        last_success: Some(at(1, 59, 0)),
        failures,
        last_error: error.map(str::to_owned),
    };
    store
        .set_job(&job("sync", Lifecycle::Running, 0, None))
        .unwrap();
    store
        .set_job(&job("sampling", Lifecycle::Running, 0, None))
        .unwrap();
    store
        .set_job(&job(
            "sync",
            Lifecycle::Degraded,
            3,
            Some("the remote is unreachable"),
        ))
        .unwrap();
    assert_eq!(
        reader.jobs().unwrap(),
        [
            job("sampling", Lifecycle::Running, 0, None),
            job(
                "sync",
                Lifecycle::Degraded,
                3,
                Some("the remote is unreachable")
            )
        ]
    );
}
