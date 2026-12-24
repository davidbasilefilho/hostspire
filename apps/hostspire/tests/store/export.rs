//! Export of closed UTC hours, late data as numbered revisions, and the exchange with synchronisation.

use std::ops::ControlFlow;

use rusqlite::Connection;
use time::OffsetDateTime;

use super::common::{TempDir, at, open, reading, record, sample};
use super::model::{
    Activity, ActivityKind, Event, EventKind, HourDocument, Inventory, Metric, SYNC_FORMAT,
    SeriesStats, Session, SessionOutcome, Severity, Stats, Uuid,
};
use super::store::{
    ExportOptions, Exports, MOST_EXPORT_HOURS, Period, ReadFilter, RetentionPolicy, SessionRecord,
    Store,
};

const MACHINE: Uuid = Uuid::from_u128(0x1234);

fn take(store: &mut Store, now: OffsetDateTime) -> Exports {
    store
        .take_exports(MACHINE, now, ExportOptions::default())
        .unwrap()
}

fn series(document: &HourDocument, minute: i64, metric: Metric) -> Option<Stats> {
    let wanted = document.hour + time::Duration::minutes(minute);
    document
        .minutes
        .iter()
        .find(|rollup| rollup.minute == wanted)
        .and_then(|rollup| rollup.series.iter().find(|series| series.metric == metric))
        .map(|series| series.stats)
}

fn event(key: &str, when: OffsetDateTime) -> Event {
    Event {
        key: key.to_owned(),
        at: when,
        kind: EventKind::AppCrash,
        severity: Severity::Error,
        source: "test".to_owned(),
        summary: "crashed".to_owned(),
        executable: None,
        session: None,
    }
}

fn session(id: u128, ended: Option<OffsetDateTime>, project: Option<&str>) -> SessionRecord {
    record(Session {
        id: Uuid::from_u128(id),
        activity: Activity {
            kind: ActivityKind::Build,
            name: "builder".to_owned(),
            executable: "builder.exe".to_owned(),
            project: project.map(str::to_owned),
        },
        started_at: at(2, 0, 0),
        ended_at: ended,
        outcome: if ended.is_some() {
            SessionOutcome::Ended
        } else {
            SessionOutcome::Open
        },
        stats: vec![SeriesStats {
            metric: Metric::CpuUtil,
            label: None,
            stats: Stats::of(1.0),
            p05: None,
            p95: None,
            foreground: None,
        }],
    })
}

/// Catches exporting an hour that is still open, or publishing a confirmed hour twice.
#[test]
#[cfg_attr(miri, ignore)]
fn only_closed_hours_are_exported_and_a_confirmed_hour_is_not_exported_again() {
    let dir = TempDir::new("export-closed");
    let mut store = open(&dir);
    store
        .record_samples(&[
            sample(at(3, 10, 0), vec![reading(Metric::CpuUtil, None, 10.0)]),
            sample(at(3, 10, 30), vec![reading(Metric::CpuUtil, None, 30.0)]),
            sample(at(3, 20, 0), vec![reading(Metric::CpuUtil, None, 50.0)]),
            sample(at(4, 5, 0), vec![reading(Metric::CpuUtil, None, 70.0)]),
        ])
        .unwrap();

    assert_eq!(
        take(&mut store, at(3, 59, 59)),
        Exports::default(),
        "the hour is still open"
    );
    let first = take(&mut store, at(4, 30, 0));

    assert_eq!(first.hours.len(), 1, "hour 4 is still open");
    let hour = &first.hours[0];
    assert_eq!(hour.revision, 0);
    assert_eq!(hour.document.format, SYNC_FORMAT);
    assert_eq!(hour.document.machine, MACHINE);
    assert_eq!(hour.document.hour, at(3, 0, 0));
    assert_eq!(
        series(&hour.document, 10, Metric::CpuUtil),
        Some(Stats {
            count: 2,
            sum: 40.0,
            min: 10.0,
            max: 30.0
        })
    );
    assert_eq!(
        series(&hour.document, 20, Metric::CpuUtil),
        Some(Stats::of(50.0))
    );

    store.acknowledge(&[(at(3, 0, 0), 0)], &[]).unwrap();
    assert_eq!(take(&mut store, at(4, 32, 0)), Exports::default());

    // Hour 4 closes later.
    let second = take(&mut store, at(5, 0, 0));
    assert_eq!(second.hours.len(), 1);
    assert_eq!(
        (second.hours[0].revision, second.hours[0].document.hour),
        (0, at(4, 0, 0))
    );
}

/// Catches late data that overwrites a published hour, is lost, or does not add up to the whole hour.
#[test]
#[cfg_attr(miri, ignore)]
fn late_data_for_a_published_hour_becomes_a_numbered_file_that_merges_exactly() {
    let dir = TempDir::new("export-late");
    let mut store = open(&dir);
    let original = [sample(
        at(3, 10, 0),
        vec![reading(Metric::CpuUtil, None, 10.0)],
    )];
    let late = [
        sample(at(3, 10, 20), vec![reading(Metric::CpuUtil, None, 40.0)]),
        sample(at(3, 50, 0), vec![reading(Metric::CpuUtil, None, 5.0)]),
    ];
    store.record_samples(&original).unwrap();
    let first = take(&mut store, at(4, 0, 0));
    store
        .acknowledge(&[(at(3, 0, 0), first.hours[0].revision)], &[])
        .unwrap();

    // The service records the readings of the closed hour late, and an event is read late from a log.
    store.record_samples(&late).unwrap();
    store
        .record_events(&[event("log:1", at(3, 40, 0))], None)
        .unwrap();
    let second = take(&mut store, at(4, 10, 0));

    assert_eq!(second.hours.len(), 1);
    let revision = &second.hours[0];
    assert_eq!(revision.revision, 1);
    assert_eq!(revision.document.events.len(), 1);
    // The late file carries only the new readings, never the ones already published.
    assert_eq!(
        series(&revision.document, 10, Metric::CpuUtil),
        Some(Stats::of(40.0))
    );
    // Merging both files equals everything that was recorded.
    let mut merged = series(&first.hours[0].document, 10, Metric::CpuUtil).unwrap();
    merged.merge(&series(&revision.document, 10, Metric::CpuUtil).unwrap());
    assert_eq!(
        merged,
        Stats {
            count: 2,
            sum: 50.0,
            min: 10.0,
            max: 40.0
        }
    );

    store.acknowledge(&[(at(3, 0, 0), 1)], &[]).unwrap();
    store
        .record_events(&[event("log:2", at(3, 55, 0))], None)
        .unwrap();
    let third = take(&mut store, at(4, 20, 0));
    assert_eq!(third.hours[0].revision, 2, "a number is never reused");
}

/// Catches data lost or repeated when the process dies between taking exports and confirming them.
#[test]
#[cfg_attr(miri, ignore)]
fn a_crash_between_taking_and_confirming_neither_loses_nor_repeats_data() {
    let dir = TempDir::new("export-crash");
    let mut store = open(&dir);
    store
        .record_samples(&[sample(
            at(3, 10, 0),
            vec![reading(Metric::CpuUtil, None, 10.0)],
        )])
        .unwrap();
    store
        .record_events(&[event("log:1", at(3, 15, 0))], None)
        .unwrap();
    let before_crash = take(&mut store, at(4, 0, 0));
    drop(store);

    // After the restart the data is handed out again, once, as the same document.
    let mut store = open(&dir);
    let after_restart = take(&mut store, at(4, 5, 0));
    assert_eq!(after_restart, before_crash);
    assert_eq!(after_restart.hours.len(), 1);

    // It was published but the confirmation was lost, so it is handed out and confirmed again.
    store.acknowledge(&[(at(3, 0, 0), 0)], &[]).unwrap();
    drop(store);
    let mut store = open(&dir);
    assert_eq!(take(&mut store, at(4, 6, 0)), Exports::default());
}

/// Catches a machine with a new id publishing data it had already frozen under the old one.
#[test]
#[cfg_attr(miri, ignore)]
fn a_machine_that_was_issued_a_new_id_publishes_data_frozen_earlier_under_the_new_one() {
    let dir = TempDir::new("export-reissue");
    let mut store = open(&dir);
    store
        .record_samples(&[sample(
            at(3, 10, 0),
            vec![reading(Metric::CpuUtil, None, 10.0)],
        )])
        .unwrap();
    take(&mut store, at(4, 0, 0));

    let new_id = Uuid::from_u128(0x9999);
    let exports = store
        .take_exports(new_id, at(4, 1, 0), ExportOptions::default())
        .unwrap();

    assert_eq!(exports.hours[0].document.machine, new_id);
}

/// Catches exporting a session that is still open, or exporting a session again after a later change.
#[test]
#[cfg_attr(miri, ignore)]
fn sessions_are_exported_when_they_end_and_events_in_the_hour_they_happened() {
    let dir = TempDir::new("export-records");
    let mut store = open(&dir);
    store
        .record_session(&session(1, None, Some("secret-project")))
        .unwrap();
    store
        .record_events(&[event("a", at(2, 30, 0))], None)
        .unwrap();

    let early = take(&mut store, at(3, 0, 0));
    assert_eq!(
        early.hours.len(),
        1,
        "the open session is not exported, the event is"
    );
    assert!(early.hours[0].document.sessions.is_empty());
    assert_eq!(early.hours[0].document.events.len(), 1);
    store.acknowledge(&[(at(2, 0, 0), 0)], &[]).unwrap();

    store
        .record_session(&session(1, Some(at(5, 15, 0)), Some("secret-project")))
        .unwrap();
    let ended = take(&mut store, at(6, 0, 0));
    assert_eq!(ended.hours.len(), 1);
    assert_eq!(
        ended.hours[0].document.hour,
        at(5, 0, 0),
        "a session belongs to the hour it ended in"
    );
    assert_eq!(ended.hours[0].document.sessions.len(), 1);
    store.acknowledge(&[(at(5, 0, 0), 0)], &[]).unwrap();

    // A session is exported once; later changes stay local.
    store
        .record_session(&session(1, Some(at(5, 20, 0)), None))
        .unwrap();
    assert_eq!(take(&mut store, at(7, 0, 0)), Exports::default());
}

/// Catches process or project names reaching the data repository without being enabled.
#[test]
#[cfg_attr(miri, ignore)]
fn process_names_and_project_names_leave_the_machine_only_when_enabled() {
    let build = |dir: &TempDir| {
        let mut store = open(dir);
        store
            .record_samples(&[sample(
                at(3, 10, 0),
                vec![
                    reading(Metric::CpuUtil, None, 10.0),
                    reading(Metric::ProcessCpu, Some("secret.exe"), 90.0),
                    reading(Metric::ProcessMem, Some("secret.exe"), 1.0),
                ],
            )])
            .unwrap();
        let mut build = session(1, Some(at(3, 20, 0)), Some("secret-project"));
        build.detail.program = "build:secret-project:cargo".to_owned();
        store.record_session(&build).unwrap();
        store
    };

    let dir = TempDir::new("export-private");
    let mut store = build(&dir);
    let private = store
        .take_exports(MACHINE, at(4, 0, 0), ExportOptions::default())
        .unwrap();
    let json = serde_json::to_string(&private.hours[0].document).unwrap();
    assert!(!json.contains("secret"), "{json}");
    let program = &private.hours[0].session_details[0].detail.program;
    assert_eq!(
        program, "build:?:cargo",
        "the identity names the project too"
    );
    assert!(json.contains("cpu.util"));
    assert_eq!(private.hours[0].document.minutes[0].series.len(), 1);

    let dir = TempDir::new("export-opt-in");
    let mut store = build(&dir);
    let options = ExportOptions {
        include_processes: true,
        include_projects: true,
    };
    let shared = store.take_exports(MACHINE, at(4, 0, 0), options).unwrap();
    let json = serde_json::to_string(&shared.hours[0].document).unwrap();
    assert!(
        json.contains("secret.exe") && json.contains("secret-project"),
        "{json}"
    );
}

/// Catches a document that was frozen while names were shared leaving with them after the options
/// were turned off, which the freezing alone cannot prevent.
#[test]
#[cfg_attr(miri, ignore)]
fn a_document_frozen_while_names_were_shared_does_not_carry_them_once_they_are_not() {
    let dir = TempDir::new("export-restrict");
    let mut store = open(&dir);
    store
        .record_samples(&[sample(
            at(3, 10, 0),
            vec![
                reading(Metric::CpuUtil, None, 10.0),
                reading(Metric::ProcessCpu, Some("secret.exe"), 90.0),
            ],
        )])
        .unwrap();
    let mut build = session(1, Some(at(3, 20, 0)), Some("secret-project"));
    build.detail.program = "build:secret-project:cargo".to_owned();
    store.record_session(&build).unwrap();
    let shared = ExportOptions {
        include_processes: true,
        include_projects: true,
    };
    let frozen = store.take_exports(MACHINE, at(4, 0, 0), shared).unwrap();
    assert!(
        serde_json::to_string(&frozen.hours[0].document)
            .unwrap()
            .contains("secret")
    );

    let private = take(&mut store, at(4, 1, 0));

    let document = serde_json::to_string(&private.hours[0].document).unwrap();
    let details = serde_json::to_string(&private.hours[0].session_details).unwrap();
    assert!(!document.contains("secret") && !details.contains("secret"));
    assert_eq!(private.hours[0].document.minutes[0].series.len(), 1);
}

/// Catches a backlog handed out whole in one call, which holds the memory and the database for as
/// long as the backlog is long, and hours lost or repeated when it is handed out in steps.
#[test]
#[cfg_attr(miri, ignore)]
fn a_backlog_is_handed_out_in_bounded_steps_that_add_up_to_all_of_it() {
    let dir = TempDir::new("export-backlog");
    let mut store = open(&dir);
    let hours = i64::try_from(MOST_EXPORT_HOURS).unwrap() + 10;
    let samples: Vec<_> = (0..hours)
        .map(|hour| sample(at(hour, 10, 0), vec![reading(Metric::CpuUtil, None, 5.0)]))
        .collect();
    store.record_samples(&samples).unwrap();
    let now = at(hours + 1, 0, 0);

    let previewed = store
        .preview_exports(MACHINE, now, ExportOptions::default())
        .unwrap();
    let mut exports = take(&mut store, now);
    assert_eq!(exports, previewed, "the preview shows the first step");
    assert_eq!(exports.hours.len(), MOST_EXPORT_HOURS);
    assert_eq!(exports.remaining, 10);

    let mut handed_out = Vec::new();
    loop {
        let published: Vec<_> = exports
            .hours
            .iter()
            .map(|hour| (hour.document.hour, hour.revision))
            .collect();
        handed_out.extend(published.iter().map(|(hour, _)| *hour));
        store.acknowledge(&published, &[]).unwrap();
        if exports.remaining == 0 {
            break;
        }
        exports = take(&mut store, now);
    }
    let everything: Vec<_> = (0..hours).map(|hour| at(hour, 0, 0)).collect();
    assert_eq!(handed_out, everything);
}

/// Catches a series listed twice in one minute by the preview when readings of an hour are both
/// pending as a rollup and still in ticks, which a file cannot hold, and a preview that then differs
/// from what taking hands out.
#[test]
#[cfg_attr(miri, ignore)]
fn the_preview_lists_a_series_once_when_an_hour_is_both_packed_and_late() {
    let dir = TempDir::new("export-late-tick");
    let mut store = open(&dir);
    store
        .record_samples(&[sample(
            at(3, 10, 0),
            vec![reading(Metric::CpuUtil, None, 10.0)],
        )])
        .unwrap();
    store.pack(at(5, 0, 0)).unwrap();
    // A day of readings much later lets retention forget that hour 3 was packed.
    let later = at(24 * 100, 0, 0);
    let recent: Vec<_> = (1..=24)
        .map(|hour| {
            sample(
                later - time::Duration::hours(hour),
                vec![reading(Metric::CpuUtil, None, 1.0)],
            )
        })
        .collect();
    store.record_samples(&recent).unwrap();
    store.pack(later).unwrap();
    store.prune(later, &RetentionPolicy::default()).unwrap();
    store
        .record_samples(&[sample(
            at(3, 10, 30),
            vec![reading(Metric::CpuUtil, None, 20.0)],
        )])
        .unwrap();

    let previewed = store
        .preview_exports(MACHINE, later, ExportOptions::default())
        .unwrap();

    let hour = previewed
        .hours
        .iter()
        .find(|hour| hour.document.hour == at(3, 0, 0))
        .unwrap();
    assert_eq!(hour.document.minutes.len(), 1);
    assert_eq!(hour.document.minutes[0].series.len(), 1);
    assert_eq!(
        series(&hour.document, 10, Metric::CpuUtil),
        Some(Stats {
            count: 2,
            sum: 30.0,
            min: 10.0,
            max: 20.0
        })
    );
    assert_eq!(take(&mut store, later), previewed);
}

/// Catches rollups of a metric that a newer version added being deleted unpublished, or an hour that
/// holds only them being handed out again for ever.
#[test]
#[cfg_attr(miri, ignore)]
fn pending_rollups_of_an_unknown_metric_are_kept_and_never_make_an_endless_backlog() {
    let dir = TempDir::new("export-unknown-metric");
    let mut store = open(&dir);
    {
        let conn = Connection::open(dir.db()).unwrap();
        conn.execute(
            "INSERT INTO series (id, metric, label, scale) VALUES (900, 'future.metric', '', 10.0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rollup_pending (hour, series, data) VALUES (?1, 900, x'00')",
            [at(3, 0, 0).unix_timestamp() * 1000],
        )
        .unwrap();
    }

    assert_eq!(take(&mut store, at(5, 0, 0)), Exports::default());

    let kept: i64 = Connection::open(dir.db())
        .unwrap()
        .query_row("SELECT count(*) FROM rollup_pending", [], |row| row.get(0))
        .unwrap();
    assert_eq!(kept, 1);
}

/// Catches an entry that a newer version wrote, an event kind or a metric, making a whole read or
/// publication fail, or being left out without anyone being told how many.
#[test]
#[cfg_attr(miri, ignore)]
fn entries_a_newer_version_wrote_are_left_out_and_counted_and_the_rest_is_read() {
    let dir = TempDir::new("export-newer");
    let mut store = open(&dir);
    store
        .record_events(&[event("log:1", at(2, 0, 0))], None)
        .unwrap();
    store
        .record_session(&session(1, Some(at(2, 30, 0)), None))
        .unwrap();
    {
        let conn = Connection::open(dir.db()).unwrap();
        conn.execute(
            "INSERT INTO event (key, at, kind, severity, source, summary)
             VALUES ('log:future', ?1, 'future_kind', 'error', 'test', 'x')",
            [at(2, 10, 0).unix_timestamp() * 1000],
        )
        .unwrap();
        conn.execute(
            "UPDATE session SET stats = json_insert(stats, '$[#]', json(
                 '{\"metric\":\"future.metric\",\"count\":1,\"sum\":1.0,\"min\":1.0,\"max\":1.0}'))",
            [],
        )
        .unwrap();
    }
    let period = Period::new(at(0, 0, 0), at(24, 0, 0)).unwrap();

    let (events, skipped) = store.events_with_skipped(period).unwrap();
    assert_eq!((events.len(), skipped), (1, 1));
    assert_eq!(store.sessions(period).unwrap()[0].session.stats.len(), 1);
    let mut seen = 0;
    let skipped = store
        .read(period, &ReadFilter::default(), |_| {
            seen += 1;
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(skipped, 2, "the event and the metric of the session");
    assert!(seen > 0);

    let exports = take(&mut store, at(5, 0, 0));
    assert_eq!(exports.skipped, 2);
    assert_eq!(exports.hours[0].document.events.len(), 1);
    assert_eq!(exports.hours[0].document.sessions[0].stats.len(), 1);
}

/// Catches publishing an inventory twice after confirmation, or a machine document built from the wrong fields.
#[test]
#[cfg_attr(miri, ignore)]
fn changed_inventories_are_exported_until_confirmed_and_describe_the_machine() {
    let dir = TempDir::new("export-inventory");
    let mut store = open(&dir);
    let mut inventory = Inventory::default();
    inventory.os.name = "Example OS".to_owned();
    inventory.os.version = Some("1".to_owned());
    inventory.cpu.model = "Example CPU".to_owned();
    inventory.gpus.push(super::model::Gpu {
        name: "Example GPU".to_owned(),
        ..Default::default()
    });
    store.record_inventory(at(1, 0, 0), &inventory).unwrap();

    let exports = take(&mut store, at(1, 1, 0));
    assert_eq!(exports.inventories.len(), 1);
    assert_eq!(exports.inventories[0].at, at(1, 0, 0));
    assert_eq!(take(&mut store, at(1, 2, 0)), exports);
    store.acknowledge(&[], &[at(1, 0, 0)]).unwrap();
    assert_eq!(take(&mut store, at(1, 3, 0)), Exports::default());

    let document = store.machine_document(MACHINE, "Desk", "0.1.0").unwrap();
    assert_eq!(
        (
            document.os.as_str(),
            document.cpu.as_str(),
            document.gpus.as_slice(),
            document.display_name.as_str()
        ),
        (
            "Example OS 1",
            "Example CPU",
            ["Example GPU".to_owned()].as_slice(),
            "Desk"
        )
    );
    assert_eq!((document.machine, document.format), (MACHINE, SYNC_FORMAT));
}

/// Catches a long session exported twice, in the wrong hour, or without its series.
#[test]
#[cfg_attr(miri, ignore)]
fn a_session_that_spans_hours_and_midnight_leaves_once_with_its_series_in_the_hour_it_ended() {
    use super::store::{SessionExtras, SessionSeries, Track};

    let dir = TempDir::new("export-long-session");
    let mut store = open(&dir);
    // 23:30 on the first day to 01:10 on the second: three hours, one midnight. Samples exist in each hour.
    for hour in [23, 24, 25] {
        store
            .record_samples(&[sample(
                at(hour, 10, 0),
                vec![reading(Metric::CpuUtil, None, 10.0)],
            )])
            .unwrap();
    }
    let readings: Vec<_> = (0..600)
        .map(|index| Some(40.0 + f64::from(index % 7)))
        .collect();
    let mut long = session(1, Some(at(25, 10, 0)), None);
    long.session.started_at = at(23, 30, 0);
    long.detail.foreground_seconds = 5000;
    long.detail.driver_version = Some("551.23".to_owned());
    long.detail.series = Some(SessionSeries {
        start: at(23, 30, 0),
        interval_seconds: 10,
        tracks: vec![Track::new(Metric::GpuUtil, None, &readings)],
    });
    store.record_session(&long).unwrap();

    let exports = take(&mut store, at(30, 0, 0));

    let carrying: Vec<_> = exports
        .hours
        .iter()
        .filter(|hour| !hour.document.sessions.is_empty())
        .collect();
    assert_eq!(carrying.len(), 1, "once, however many hours it spans");
    assert_eq!(carrying[0].document.hour, at(25, 0, 0));
    assert_eq!(carrying[0].document.sessions[0].started_at, at(23, 30, 0));
    assert_eq!(
        exports.hours.len(),
        3,
        "the hours it passed through still carry their own samples"
    );
    let SessionExtras { id, detail } = &carrying[0].session_details[0];
    assert_eq!(*id, carrying[0].document.sessions[0].id);
    assert_eq!(
        (detail.foreground_seconds, detail.driver_version.as_deref()),
        (5000, Some("551.23"))
    );
    assert_eq!(
        detail.series, long.detail.series,
        "the series is the one that was stored, and survives being frozen"
    );
    // In the file the series reads in real units and ISO times, without steps or scales.
    let json = serde_json::to_string(&carrying[0].session_details[0]).unwrap();
    assert!(
        json.contains(r#""start":"2026-03-02T23:30:00Z""#)
            && json.contains(r#""values":[40.0,41.0,42.0,"#)
            && !json.contains("scale"),
        "{json}"
    );

    store
        .acknowledge(
            &[(at(23, 0, 0), 0), (at(24, 0, 0), 0), (at(25, 0, 0), 0)],
            &[],
        )
        .unwrap();
    assert_eq!(take(&mut store, at(31, 0, 0)), Exports::default());
}

/// Catches a preview that differs from what the publication then writes, one that needs the writer
/// (it must work on a read-only handle), and one that hides a frozen document or a late revision.
#[test]
#[cfg_attr(miri, ignore)]
fn the_preview_is_what_taking_hands_out_and_needs_no_write() {
    let dir = TempDir::new("export-preview");
    let mut store = open(&dir);
    let options = ExportOptions::default();

    // Hour 1 is frozen and never confirmed; hour 2 is published, then gets a late event.
    store
        .record_samples(&[sample(
            at(1, 10, 0),
            vec![reading(Metric::CpuUtil, None, 5.0)],
        )])
        .unwrap();
    take(&mut store, at(2, 0, 0));
    store
        .record_samples(&[sample(
            at(2, 10, 0),
            vec![reading(Metric::CpuUtil, None, 7.0)],
        )])
        .unwrap();
    take(&mut store, at(3, 0, 0));
    store.acknowledge(&[(at(2, 0, 0), 0)], &[]).unwrap();
    store
        .record_events(&[event("late", at(2, 40, 0))], None)
        .unwrap();

    // Hour 3 is closed but still in recent ticks, with a process series that stays home, a session and an inventory.
    store
        .record_samples(&[
            sample(
                at(3, 10, 0),
                vec![
                    reading(Metric::CpuUtil, None, 10.0),
                    reading(Metric::ProcessCpu, Some("secret.exe"), 90.0),
                ],
            ),
            sample(at(3, 10, 30), vec![reading(Metric::CpuUtil, None, 30.0)]),
        ])
        .unwrap();
    store
        .record_session(&session(1, Some(at(3, 20, 0)), None))
        .unwrap();
    store
        .record_inventory(at(3, 0, 5), &Inventory::default())
        .unwrap();

    let reader = Store::open_read_only(dir.db()).unwrap();
    let previewed = reader
        .preview_exports(MACHINE, at(4, 30, 0), options)
        .unwrap();
    let hours: Vec<_> = previewed
        .hours
        .iter()
        .map(|hour| (hour.document.hour, hour.revision))
        .collect();
    assert_eq!(
        hours,
        [(at(1, 0, 0), 0), (at(2, 0, 0), 1), (at(3, 0, 0), 0)]
    );
    assert_eq!(previewed.inventories.len(), 1);
    assert_eq!(
        reader
            .preview_exports(MACHINE, at(4, 30, 0), options)
            .unwrap(),
        previewed,
        "previewing changes nothing"
    );

    assert_eq!(take(&mut store, at(4, 30, 0)), previewed);
}
