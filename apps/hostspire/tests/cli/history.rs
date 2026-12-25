//! Following one program through its whole history, comparing periods, and the events timeline.

use serde_json::Value;

use time::Duration;

use super::common::{AWKWARD, Home, ORBIT, Played, orbit_evenings, seed, session};
use super::model::{ForegroundStats, Metric, OffsetDateTime, SessionOutcome, Stats};

fn trend(overview: &Value, metric: Metric) -> &Value {
    overview["trends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trend| trend["metric"] == metric.name())
        .unwrap_or_else(|| panic!("no trend of {}: {overview}", metric.name()))
}

// Mistake caught: the history of one program covering only the default week, or a total that
// forgets a session, which makes "every hour I played" wrong.
#[test]
#[cfg_attr(miri, ignore)]
fn one_program_is_followed_over_its_whole_history_by_name() {
    let home = Home::empty();
    seed(&home);

    // The sessions are months before today, and the name is typed in another case.
    let envelope = home.envelope(&["sessions", "--app", "orbit RACER"]);

    let data = &envelope["data"];
    assert_eq!(data["program"]["name"], ORBIT);
    assert_eq!(data["overview"]["sessions"], 3);
    assert_eq!(data["overview"]["seconds"], 3600.0 + 1800.0 + 5400.0);
    assert_eq!(data["overview"]["first_started_at"], "2026-03-02T20:00:00Z");
    assert_eq!(data["overview"]["last_started_at"], "2026-03-16T20:00:00Z");
    assert_eq!(data["total_sessions"], 3);
    assert_eq!(data["sessions"].as_array().unwrap().len(), 3);
    assert_eq!(
        data["overview"]["program_versions"],
        serde_json::json!(["1.0", "1.1"])
    );
    let cpu = trend(&data["overview"], Metric::CpuUtil);
    assert_eq!(cpu["first_mean"], 40.0);
    assert_eq!(cpu["latest_mean"], 60.0);
    assert_eq!(cpu["change"], 20.0);
    assert_eq!(cpu["change_percent"], 50.0);
}

// Mistake caught: a period that leaves out what was running when it began, such as the game that is
// open now or one that ended in it, or that lists what had already ended.
#[test]
#[cfg_attr(miri, ignore)]
fn a_period_lists_the_sessions_that_ran_in_it_also_when_they_began_before_it() {
    let home = Home::empty();
    let now = OffsetDateTime::now_utc();
    let mut store = home.store();
    store.start_run(now, now - Duration::days(1)).unwrap();
    for (id, program, minutes) in [(1, "before", 60), (2, "across", 150), (3, "open", 0)] {
        let mut record = session(&Played {
            id,
            program,
            name: program,
            start: now - Duration::hours(3),
            minutes,
            cpu: 5.0,
            gpu_temp: None,
            version: "1.0",
        });
        if minutes == 0 {
            record.session.ended_at = None;
            record.session.outcome = SessionOutcome::Open;
        }
        store.record_session(&record).unwrap();
    }
    drop(store);

    let envelope = home.envelope(&["sessions", "--since", "1h"]);

    let mut listed: Vec<&str> = envelope["data"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["activity"]["name"].as_str())
        .collect();
    listed.sort_unstable();
    assert_eq!(listed, ["across", "open"], "{envelope}");
}

// Mistake caught: one of the places that show a game's mean taking the whole session, so that the same
// session has one number in the list and another in the trend, the comparison or the export.
#[test]
#[cfg_attr(miri, ignore)]
fn every_view_of_a_game_shows_its_mean_in_front() {
    let home = Home::empty();
    let mut record = session(&orbit_evenings()[0]);
    record.session.stats[0].foreground = Some(ForegroundStats {
        stats: Stats::of(77.0),
        p05: None,
        p95: None,
    });
    home.store().record_session(&record).unwrap();

    let list = home.run(&["sessions", "--app", ORBIT, "--metric", "cpu.util"]);
    assert!(list.stdout.contains("77.0"), "{}", list.stdout);
    assert!(!list.stdout.contains("40.0"), "{}", list.stdout);
    let data = home.envelope(&["sessions", "--app", ORBIT])["data"].clone();
    assert_eq!(
        trend(&data["overview"], Metric::CpuUtil)["latest_mean"],
        77.0
    );
    let report = home.envelope(&[
        "report",
        "--app",
        ORBIT,
        "--first",
        "2026-03-01..2026-03-05",
        "--second",
        "2026-03-15..2026-03-18",
    ]);
    let readings = report["data"]["readings"].as_array().unwrap();
    assert_eq!(readings[0]["first"]["mean"], 77.0, "{report}");
    let csv = home.run(&["export", "--format", "csv"]);
    let front = csv
        .stdout
        .lines()
        .find(|line| line.starts_with("session_stat_foreground,"))
        .unwrap();
    assert!(front.contains(",77,"), "{front}");
}

// Mistake caught: a frame rate shown without saying that it counts generated frames, so that a game
// that draws 60 frames and shows 120 is taken for one that runs twice as fast.
#[test]
#[cfg_attr(miri, ignore)]
fn a_frame_rate_comes_with_what_it_counts() {
    let home = Home::empty();
    let mut record = session(&orbit_evenings()[0]);
    record.session.stats[0].metric = Metric::FrameRate;
    home.store().record_session(&record).unwrap();

    for args in [
        &["sessions", "--app", ORBIT][..],
        &["report", "--app", ORBIT],
    ] {
        let envelope = home.envelope(args);
        assert!(
            envelope["notes"].to_string().contains("generated"),
            "{envelope}"
        );
    }
}

// Mistake caught: a session without a reading counting as a reading of zero, which drags a mean
// down and invents an improvement or a regression that never happened.
#[test]
#[cfg_attr(miri, ignore)]
fn a_session_that_could_not_read_a_metric_does_not_count_as_zero() {
    let home = Home::empty();
    seed(&home);

    let envelope = home.envelope(&["sessions", "--app", ORBIT]);

    let temp = trend(&envelope["data"]["overview"], Metric::GpuTemp);
    assert_eq!(
        temp["sessions_measured"], 2,
        "the third session has no reading"
    );
    assert_eq!(temp["latest_mean"], 60.0);
    assert_eq!(temp["lowest_mean"], 60.0);
    assert_eq!(temp["change"], 0.0);
}

// Mistake caught: the text of the history hiding that a column is missing for a session, or
// showing it as 0 or 0 degrees.
#[test]
#[cfg_attr(miri, ignore)]
fn the_text_marks_a_missing_reading_with_a_dash_and_says_it_is_not_zero() {
    let home = Home::empty();
    seed(&home);

    let run = home.run(&[
        "sessions",
        "--app",
        ORBIT,
        "--metric",
        Metric::GpuTemp.name(),
    ]);

    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stdout.contains("It is not zero"), "{}", run.stdout);
    let rows: Vec<&str> = run
        .stdout
        .lines()
        .filter(|line| line.trim_start().starts_with("2026-03-"))
        .collect();
    assert_eq!(rows.len(), 3, "{}", run.stdout);
    assert!(rows[0].contains("60.0"), "{}", rows[0]);
    assert!(
        rows[2].trim_end().ends_with('-'),
        "the latest row ends with a dash: {}",
        rows[2]
    );
}

// Mistake caught: a comparison of two periods that shows a metric one period lacked as a change
// from or to zero.
#[test]
#[cfg_attr(miri, ignore)]
fn a_report_between_two_periods_has_no_change_for_a_reading_one_of_them_lacks() {
    let home = Home::empty();
    seed(&home);

    let envelope = home.envelope(&[
        "report",
        "--app",
        ORBIT,
        "--first",
        "2026-03-01..2026-03-05",
        "--second",
        "2026-03-15..2026-03-18",
    ]);

    let readings = envelope["data"]["readings"].as_array().unwrap();
    let find = |metric: Metric| {
        readings
            .iter()
            .find(|entry| entry["metric"] == metric.name())
            .unwrap_or_else(|| panic!("no {} in {envelope}", metric.name()))
    };
    let cpu = find(Metric::CpuUtil);
    assert_eq!(cpu["first"]["mean"], 40.0);
    assert_eq!(cpu["second"]["mean"], 60.0);
    assert_eq!(cpu["change"], 20.0);
    let temp = find(Metric::GpuTemp);
    assert_eq!(temp["first"]["mean"], 60.0);
    assert!(
        temp["second"].is_null(),
        "no reading in the second period: {temp}"
    );
    assert!(temp["change"].is_null(), "no change can be told: {temp}");
    assert_eq!(envelope["data"]["periods"][0]["sessions"], 1);
    assert_eq!(envelope["data"]["periods"][1]["sessions"], 1);
}

// Mistake caught: a marker that is written and never shown in the timeline, so a change of setting
// cannot be tied to what happened after it.
#[test]
#[cfg_attr(miri, ignore)]
fn a_marker_appears_in_the_events_with_the_words_that_were_given() {
    let home = Home::empty();

    let marked = home.envelope(&["mark", "raised the fan curve"]);
    let events = home.envelope(&["events"]);

    assert_eq!(marked["data"]["recorded"], true);
    let found: Vec<&Value> = events["data"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["kind"] == "marker")
        .collect();
    assert_eq!(found.len(), 1, "{events}");
    assert_eq!(found[0]["summary"], "raised the fan curve");
}

// Mistake caught: events whose text has a line break or quotes breaking the text table into extra
// rows or lines that no longer line up.
#[test]
#[cfg_attr(miri, ignore)]
fn an_event_text_with_a_line_break_stays_on_one_row_in_the_text() {
    let home = Home::empty();
    seed(&home);

    let run = home.run(&["events", "--since", "2026-03-01", "--until", "2026-03-05"]);

    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(!run.stdout.contains("\nsecond line"), "{}", run.stdout);
    assert!(run.stdout.contains("second line"), "{}", run.stdout);
    let json = home.envelope(&["events", "--since", "2026-03-01", "--until", "2026-03-05"]);
    let summaries: Vec<&str> = json["data"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|event| event["summary"].as_str())
        .collect();
    assert!(
        summaries.contains(&AWKWARD),
        "JSON keeps the text exact: {summaries:?}"
    );
}
