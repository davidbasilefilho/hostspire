//! The one supervisor that runs every job: schedule, failures, stopping and what ends the service.

use std::time::Duration;

use hostspire::daemon::daemon_state;
use hostspire::store::Lifecycle;
use tokio::time::Instant;

use super::common::{Fakes, Step, pass};

// Mistake caught: a job that fails or panics taking the others down with it, never coming back,
// or keeping its long delay after it worked again.
#[tokio::test(start_paused = true)]
async fn a_failing_and_a_panicking_job_back_off_and_recover_while_another_job_keeps_its_pace() {
    let mut fakes = Fakes::begin();
    let flaky = fakes.job(
        "flaky",
        60,
        false,
        &[
            Step::Fail,
            Step::Fail,
            Step::Fail,
            Step::Work,
            Step::Fail,
            Step::Work,
        ],
    );
    let panicky = fakes.job("panicky", 60, false, &[Step::Panic, Step::Panic]);
    let steady = fakes.job("steady", 10, true, &[]);
    let running = fakes.start();

    pass(2).await;
    assert_eq!(
        daemon_state(&running.reports.borrow()),
        Lifecycle::Degraded,
        "a failing job makes the service degraded"
    );
    pass(123).await;

    // After a failure the retry comes after 1 s, 2 s, 4 s; the interval starts over after a
    // success; and the next failure waits 1 s again, not 8 s.
    assert_eq!(flaky.started(), [0, 1, 3, 7, 67, 68]);
    // A panic is a failure like any other.
    assert_eq!(panicky.started(), [0, 1, 3, 63, 123]);
    let expected: Vec<u64> = (0..=12).map(|beat| beat * 10).collect();
    assert_eq!(steady.started(), expected);

    assert_eq!(running.report("flaky").failures, 4);
    assert_eq!(running.report("panicky").failures, 2);
    assert_eq!(running.report("steady").failures, 0);
    assert_eq!(
        daemon_state(&running.reports.borrow()),
        Lifecycle::Running,
        "the service is running again once every job worked"
    );
}

// Mistake caught: the delay after a failure growing without a bound, so that a job that failed
// for an hour waits a day after the cause is gone, or having no delay at all and hammering
// whatever is failing.
#[tokio::test(start_paused = true)]
async fn the_delay_after_a_failure_grows_from_one_second_to_five_minutes_and_stays_there() {
    let mut fakes = Fakes::begin();
    let failing = fakes.job("failing", 1000, false, &[Step::Fail; 12]);
    let _running = fakes.start();

    pass(1200).await;

    assert_eq!(
        failing.started(),
        [0, 1, 3, 7, 15, 31, 63, 127, 255, 511, 811, 1111]
    );
}

// Mistake caught: starts missed during a long step piling up and then running one after the
// other, which is what happens after the machine sleeps, or overlapping steps of one job.
#[tokio::test(start_paused = true)]
async fn starts_missed_during_a_long_step_become_one_instead_of_piling_up() {
    let mut fakes = Fakes::begin();
    let slow = fakes.job("slow", 10, false, &[Step::Take(55)]);
    let _running = fakes.start();

    pass(95).await;

    // Five starts were missed. One follows at once, and then the schedule goes on in step.
    assert_eq!(slow.started(), [0, 55, 60, 70, 80, 90]);
}

// Mistake caught: stopping that waits for a job that hangs, so that the system kills the service
// before it closed sessions and marked a clean shutdown, or that skips what the other jobs hold.
#[tokio::test(start_paused = true)]
async fn stopping_finishes_the_jobs_and_ends_at_the_budget_when_one_hangs() {
    let mut fakes = Fakes::begin();
    let saver = fakes.job("saver", 10, true, &[]);
    let hung = fakes.job("hung", 10, false, &[Step::Hang]);
    let running = fakes.start();
    pass(25).await;
    assert!(!saver.finished());

    let before = Instant::now();
    let report = running.supervisor.stop(Duration::from_secs(8)).await;
    let took = before.elapsed();

    assert!(took < Duration::from_secs(9), "stopping took {took:?}");
    assert!(
        saver.finished(),
        "the job that holds data was asked to finish"
    );
    assert_eq!(report.unfinished, ["hung"]);
    assert!(report.finish_errors.is_empty());
    assert_eq!(hung.started(), [0], "the hung step was never repeated");
}

// Mistake caught: a storage failure that cannot be recovered being retried forever while the
// service claims to run, instead of reaching the life cycle, which ends the service with the
// storage exit code.
#[tokio::test(start_paused = true)]
async fn a_storage_failure_that_cannot_be_recovered_reaches_the_life_cycle() {
    let mut fakes = Fakes::begin();
    let _broken = fakes.job("broken", 10, false, &[Step::Corrupt]);
    let _steady = fakes.job("steady", 10, true, &[]);
    let running = fakes.start();

    let fatal = tokio::time::timeout(Duration::from_secs(60), running.supervisor.fatal())
        .await
        .expect("the failure was reported");

    assert_eq!(fatal.job, "broken");
}

// Mistake caught: any failure ending the service. A database that another process holds for a
// moment, a job that fails and a job that panics are not reasons to stop recording.
#[tokio::test(start_paused = true)]
async fn failures_that_can_pass_never_end_the_service() {
    let mut fakes = Fakes::begin();
    let _busy = fakes.job("busy", 10, false, &[Step::Busy; 100]);
    let _failing = fakes.job("failing", 10, false, &[Step::Fail; 100]);
    let _panicking = fakes.job("panicking", 10, false, &[Step::Panic; 100]);
    let running = fakes.start();

    let ended = tokio::time::timeout(Duration::from_secs(900), running.supervisor.fatal()).await;

    assert!(ended.is_err(), "the service went on for fifteen minutes");
    assert_eq!(daemon_state(&running.reports.borrow()), Lifecycle::Degraded);
}
