//! The one supervisor that runs every job: schedule, failures, stopping and what ends the service.

use std::time::Duration;

use hostspire::daemon::{Stuck, daemon_state};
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

    // The retries come after 1 s and 2 s; the third failure in a row waits for the interval, which
    // starts over after a success; and the next failure waits 1 s again.
    assert_eq!(flaky.started(), [0, 1, 3, 63, 123, 124]);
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
    let failing = fakes.job("failing", 1, false, &[Step::Fail; 12]);
    let _running = fakes.start();

    pass(1200).await;

    assert_eq!(
        failing.started(),
        [0, 1, 3, 7, 15, 31, 63, 127, 255, 511, 811, 1111]
    );
}

// Mistake caught: a job that runs once an hour, such as the synchronisation, retrying every few
// seconds for as long as it fails, which asks a remote that is down more often than a remote that
// is up.
#[tokio::test(start_paused = true)]
async fn a_job_that_failed_three_times_is_not_tried_again_sooner_than_its_interval() {
    let mut fakes = Fakes::begin();
    let hourly = fakes.job("hourly", 100, false, &[Step::Fail; 6]);
    let _running = fakes.start();

    pass(310).await;

    // The first two retries come at once; from the third failure on, the interval is the floor.
    assert_eq!(hourly.started(), [0, 1, 3, 103, 203, 303]);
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

// Mistake caught: stopping that waits for an essential job that hangs, so that the system kills the
// service before it closed sessions and marked a clean shutdown, or that skips what the other jobs
// hold.
#[tokio::test(start_paused = true)]
async fn stopping_finishes_the_jobs_and_ends_at_the_budget_when_an_essential_one_hangs() {
    let mut fakes = Fakes::begin();
    let saver = fakes.job("saver", 10, true, &[]);
    let hung = fakes.job("hung", 10, true, &[Step::Hang]);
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

// Mistake caught: a step of a job that holds nothing unsaved, such as a scan or a synchronisation,
// making the stop wait for the whole budget and then count as unclean, which a logoff then answers
// with a crash that the history reports at the next start.
#[tokio::test(start_paused = true)]
async fn the_step_of_a_job_that_holds_nothing_is_dropped_and_does_not_hold_up_the_stop() {
    let mut fakes = Fakes::begin();
    let saver = fakes.job("saver", 10, true, &[Step::Take(2)]);
    let scan = fakes.job("scan", 10, false, &[Step::Hang]);
    let running = fakes.start();
    pass(1).await;

    let before = Instant::now();
    let report = running.supervisor.stop(Duration::from_secs(8)).await;
    let took = before.elapsed();

    assert!(
        took < Duration::from_secs(3),
        "stopping waited for the essential step only, and took {took:?}"
    );
    assert!(saver.finished(), "the essential step ended and then saved");
    assert!(scan.finished(), "the dropped job was still asked to finish");
    assert!(
        report.unfinished.is_empty(),
        "nothing was left running: {:?}",
        report.unfinished
    );
    assert_eq!(report.dropped, ["scan"]);
}

// Mistake caught: storage that cannot be used at all being retried for ever while the service
// claims to run, instead of reaching the life cycle, which ends the service with the storage exit
// code.
#[tokio::test(start_paused = true)]
async fn storage_that_cannot_be_used_at_all_reaches_the_life_cycle_when_an_essential_job_finds_it()
{
    for step in [Step::NotADatabase, Step::NewerDatabase] {
        let mut fakes = Fakes::begin();
        let _broken = fakes.job("broken", 10, true, &[step]);
        let _steady = fakes.job("steady", 10, true, &[]);
        let running = fakes.start();

        let found = tokio::time::timeout(Duration::from_secs(60), running.supervisor.fatal()).await;

        assert!(found.is_ok(), "{step:?} was not reported");
        assert_eq!(found.unwrap().job, "broken");
    }
}

// Mistake caught: any failure ending the service. A database that another process holds for a
// moment, a row that cannot be read, a job that fails or panics, and storage that an optional job
// finds unusable are not reasons to stop recording: the service ends for storage that nothing
// cures, found by a job that it cannot do without.
#[tokio::test(start_paused = true)]
async fn failures_that_can_pass_or_that_stay_with_their_job_never_end_the_service() {
    let mut fakes = Fakes::begin();
    let _busy = fakes.job("busy", 10, true, &[Step::Busy; 100]);
    let _row = fakes.job("row", 10, true, &[Step::BadRow; 100]);
    let _failing = fakes.job("failing", 10, false, &[Step::Fail; 100]);
    let _panicking = fakes.job("panicking", 10, false, &[Step::Panic; 100]);
    let _optional = fakes.job("optional", 10, false, &[Step::NotADatabase; 100]);
    let running = fakes.start();

    let ended = tokio::time::timeout(Duration::from_secs(900), running.supervisor.fatal()).await;

    assert!(ended.is_err(), "the service went on for fifteen minutes");
    assert_eq!(daemon_state(&running.reports.borrow()), Lifecycle::Degraded);
}

// Mistake caught: a job whose steps keep running into their time limit staying unnoticed, because
// each step is ended and counted as one more failure, while the thread of a step that was ended
// may still run and the job may never work again; and, the other way, time-outs that a success
// separates being added up into a restart of the whole service.
#[tokio::test(start_paused = true)]
async fn three_time_outs_in_a_row_mark_a_job_as_stuck_and_a_success_starts_the_count_over() {
    let mut fakes = Fakes::begin();
    let _stuck = fakes.limited("stuck", 10, 5, false, &[Step::Hang, Step::Hang, Step::Hang]);
    let _recovering = fakes.limited(
        "recovering",
        10,
        5,
        false,
        &[
            Step::Hang,
            Step::Hang,
            Step::Work,
            Step::Hang,
            Step::Hang,
            Step::Work,
        ],
    );
    let running = fakes.start();
    let mut stuck = running.supervisor.stuck();

    // The steps of "stuck" end at 5 s, 11 s and 18 s.
    pass(12).await;
    assert!(
        !stuck.has_changed().unwrap(),
        "two time-outs are not a stuck job"
    );
    pass(48).await;

    assert!(stuck.has_changed().unwrap());
    assert_eq!(
        *stuck.borrow_and_update(),
        Some(Stuck {
            job: "stuck",
            timeouts: 3,
        })
    );
    assert_eq!(
        running.report("recovering").failures,
        4,
        "the other job timed out four times, never three in a row"
    );
}
