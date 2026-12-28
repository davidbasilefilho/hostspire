//! The commands that read the machine they run on: `watch` and `doctor`. What the machine has
//! differs between the computers that run the tests, so these check what must hold on all of them.

use serde_json::Value;

use super::common::Home;

// Mistake caught: a reading that could not be taken being printed as a value, or listed as both
// present and unavailable, which is how a missing sensor ends up as 0 on a chart.
#[test]
#[cfg_attr(miri, ignore)]
fn watch_never_shows_a_reading_it_also_calls_unavailable() {
    let home = Home::empty();

    let envelope = home.envelope(&["watch", "--count", "1", "--interval", "1"]);

    assert_eq!(envelope["command"], "watch");
    let data = &envelope["data"];
    let readings = data["readings"].as_array().unwrap();
    for reading in readings {
        assert!(
            reading["value"].as_f64().is_some_and(f64::is_finite),
            "{reading}"
        );
        assert!(reading["unit"].is_string(), "{reading}");
    }
    for gap in data["unavailable"].as_array().unwrap() {
        assert!(
            gap["reason"]
                .as_str()
                .is_some_and(|reason| !reason.is_empty()),
            "{gap}"
        );
        assert!(
            !readings
                .iter()
                .any(|reading| reading["metric"] == gap["metric"]),
            "{gap} is also among the readings"
        );
    }
}

// Mistake caught: a source that does not work being left out of the report, or shown without the
// reason, which leaves a person guessing why a reading is missing; or a source that is merely
// unavailable making the command fail.
#[test]
#[cfg_attr(miri, ignore)]
fn doctor_gives_a_reason_for_every_source_that_does_not_work() {
    let home = Home::empty();

    let envelope = home.envelope(&["doctor"]);

    let data = &envelope["data"];
    let state_of = |name: &str| {
        data["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|check| check["name"] == name)
            .map(|check| check["state"].clone())
            .unwrap_or(Value::Null)
    };
    assert_eq!(state_of("configuration"), "ok");
    assert_eq!(state_of("database"), "inactive", "no database exists yet");
    let sources = data["sources"].as_array().unwrap();
    assert!(!sources.is_empty(), "{envelope}");
    for source in sources {
        match source["state"].as_str().unwrap() {
            "working" => assert!(source["reason"].is_null(), "{source}"),
            "unavailable" => assert!(
                source["reason"]
                    .as_str()
                    .is_some_and(|reason| !reason.is_empty()),
                "{source}"
            ),
            other => panic!("`{other}` is not a state of a source: {source}"),
        }
    }
}
