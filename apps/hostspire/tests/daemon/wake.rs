//! Telling that the machine slept, so that the gap in the history has a name.

use std::time::{Duration, Instant};

use hostspire::daemon::wake::{WakeDetector, wake_event};
use hostspire::model::EventKind;
use hostspire::store::{Period, Store};
use time::OffsetDateTime;

// Mistake caught: a sleep going unnoticed on a system whose monotonic clock stops while it
// sleeps, a sleep of the wall clock going unnoticed on one whose clock keeps running, or a clock
// that was set back being taken for a sleep. Each leaves a gap that reads like a crash.
#[test]
fn a_pause_is_noticed_by_whichever_clock_shows_it_and_a_clock_set_back_is_not_one() {
    let wall = OffsetDateTime::UNIX_EPOCH;
    let mono = Instant::now();
    let hour = time::Duration::hours(1);

    let mut detector = WakeDetector::new(Duration::from_secs(30));
    assert_eq!(
        detector.observe(wall, mono),
        None,
        "the first beat has nothing before it"
    );
    assert_eq!(
        detector.observe(
            wall + time::Duration::seconds(5),
            mono + Duration::from_secs(5)
        ),
        None,
        "a normal beat"
    );

    let mut both = WakeDetector::new(Duration::from_secs(30));
    both.observe(wall, mono);
    assert_eq!(
        both.observe(wall + hour, mono + Duration::from_secs(3600)),
        Some(Duration::from_secs(3600))
    );

    let mut monotonic_stopped = WakeDetector::new(Duration::from_secs(30));
    monotonic_stopped.observe(wall, mono);
    assert_eq!(
        monotonic_stopped.observe(wall + hour, mono + Duration::from_secs(5)),
        Some(Duration::from_secs(3600))
    );

    let mut wall_stopped = WakeDetector::new(Duration::from_secs(30));
    wall_stopped.observe(wall, mono);
    assert_eq!(
        wall_stopped.observe(
            wall + time::Duration::seconds(5),
            mono + Duration::from_secs(3600)
        ),
        Some(Duration::from_secs(3600))
    );

    let mut set_back = WakeDetector::new(Duration::from_secs(30));
    set_back.observe(wall + hour, mono);
    assert_eq!(set_back.observe(wall, mono + Duration::from_secs(5)), None);
}

// Mistake caught: a wake recorded as something that reads as a failure, or recorded twice for the
// same pause, which would double it in the history, or two pauses a moment apart taken for one and
// the second lost.
#[test]
#[cfg_attr(miri, ignore)]
fn a_wake_is_a_marker_that_is_stored_once_per_pause() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path().join("history.db")).unwrap();
    let at = OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(1_000);
    let gap = Duration::from_secs(3600);
    let everything = Period::new(OffsetDateTime::UNIX_EPOCH, at + time::Duration::days(1)).unwrap();

    store.record_events(&[wake_event(at, gap)], None).unwrap();
    store.record_events(&[wake_event(at, gap)], None).unwrap();

    let stored = store.events(everything).unwrap();
    assert_eq!(stored.len(), 1, "the same pause is one event");
    assert_eq!(stored[0].kind, EventKind::Marker);

    let next = at + time::Duration::seconds(5);
    store.record_events(&[wake_event(next, gap)], None).unwrap();
    assert_eq!(
        store.events(everything).unwrap().len(),
        2,
        "another pause is another event"
    );
}
