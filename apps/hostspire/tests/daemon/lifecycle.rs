//! The life cycle: what starting the service does when it cannot go on, and what stopping it leaves
//! behind.
//!
//! The service runs fake jobs on a thread of its own, with the real instance lock, storage and
//! reasons to stop, and is stopped the way `service stop` stops it. A signal is never sent to the
//! process of the test.

use std::fs;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use hostspire::config::Config;
use hostspire::daemon::stop::{stop_instance, wait_for_instance};
use hostspire::daemon::{self, Job};
use hostspire::exit::Exit;
use hostspire::paths::Paths;
use hostspire::store::{PreviousRun, Store};
use time::OffsetDateTime;

use super::common::{Fakes, Log, Step};

/// A service that runs on a thread of its own.
struct Service {
    exited: mpsc::Receiver<Exit>,
}

impl Service {
    fn start(paths: &Paths, jobs: Vec<Box<dyn Job>>) -> Service {
        let (sender, exited) = mpsc::channel();
        let paths = paths.clone();
        thread::spawn(move || {
            let _ = sender.send(daemon::run_with(paths, jobs));
        });
        Service { exited }
    }

    /// How the service ended, waiting for a minute at most. If it does not end in that time the
    /// test fails instead of hanging.
    fn exit(&self) -> Exit {
        self.exited
            .recv_timeout(Duration::from_secs(60))
            .expect("the service ended")
    }

    /// Whether the service has not ended yet.
    fn is_running(&self) -> bool {
        matches!(self.exited.try_recv(), Err(mpsc::TryRecvError::Empty))
    }
}

/// Waits for a minute at most for the job to have taken its first step, which is when the service
/// has opened storage and runs.
fn wait_until_running(job: &Log) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while job.started().is_empty() {
        assert!(Instant::now() < deadline, "the service did not start");
        thread::sleep(Duration::from_millis(50));
    }
}

/// How the last run ended, as the next start finds out.
fn how_the_last_run_ended(paths: &Paths) -> PreviousRun {
    let mut store = Store::open(paths.database()).unwrap();
    let now = OffsetDateTime::now_utc();
    store.start_run(now, now).unwrap()
}

/// Runs the daemon on a thread of its own and waits for its answer for a minute. If it does not
/// come the daemon is running, which no test here expects, and the test fails instead of hanging.
fn run_and_wait(paths: Paths) -> Exit {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(daemon::run(paths, Config::default()));
    });
    receiver
        .recv_timeout(Duration::from_secs(60))
        .expect("the daemon ended")
}

// Mistake caught: a stop that was asked for being a crash to the next start, which reports an
// unclean shutdown and closes the sessions as interrupted, on every system where the system ends
// the service by force instead of by a signal; a step that holds nothing unsaved holding up the
// stop for its whole budget; and a stop that outlasts the ten seconds that it has.
#[test]
#[cfg_attr(miri, ignore)]
fn a_stop_that_was_asked_for_is_clean_and_ends_within_the_limit_though_a_step_hangs() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let mut fakes = Fakes::begin();
    let saver = fakes.job("saver", 1, true, &[]);
    let scan = fakes.job("scan", 1, false, &[Step::Hang]);
    let service = Service::start(&paths, fakes.into_jobs());
    wait_until_running(&saver);
    wait_until_running(&scan);

    let asked = Instant::now();
    let ended = stop_instance(&paths);
    let exit = service.exit();
    let took = asked.elapsed();

    assert!(ended, "no instance was left holding the lock");
    assert_eq!(exit, Exit::Success);
    assert!(took < Duration::from_secs(10), "stopping took {took:?}");
    assert!(
        saver.finished(),
        "the job that holds data was asked to finish"
    );
    assert_eq!(how_the_last_run_ended(&paths), PreviousRun::Clean);
}

// Mistake caught: a service that the system could not run, or that ended at once, being reported as
// started, because the system accepted the request, or because an instance that was ended by force
// left the file that says who it was; or the next instance asked to stop by that old name, which it
// ignores, so that the stop takes its whole limit and then ends it by force.
#[test]
#[cfg_attr(miri, ignore)]
fn a_service_counts_as_started_only_while_an_instance_runs() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let moment = Duration::from_millis(300);
    assert!(!wait_for_instance(&paths, moment), "nothing ever ran here");
    fs::create_dir_all(paths.data_dir()).unwrap();
    fs::write(paths.instance_file(), "an-instance-that-was-ended").unwrap();
    assert!(!wait_for_instance(&paths, moment), "only its file is left");

    let mut fakes = Fakes::begin();
    let _saver = fakes.job("saver", 1, true, &[]);
    let service = Service::start(&paths, fakes.into_jobs());

    assert!(wait_for_instance(&paths, Duration::from_secs(60)));
    assert!(stop_instance(&paths));
    assert_eq!(service.exit(), Exit::Success);
    assert!(!wait_for_instance(&paths, moment), "it has ended");
}

// Mistake caught: a request to stop that an instance that has ended left behind stopping the next
// one, which then stops at once and restarts in a loop for as long as the file stays.
#[test]
#[cfg_attr(miri, ignore)]
fn a_request_left_by_an_instance_that_ended_does_not_stop_the_next_one() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    fs::create_dir_all(paths.data_dir()).unwrap();
    fs::write(paths.stop_request(), "an-instance-that-has-ended").unwrap();
    let mut fakes = Fakes::begin();
    let saver = fakes.job("saver", 1, true, &[]);
    let service = Service::start(&paths, fakes.into_jobs());
    wait_until_running(&saver);

    // A request is looked for twice a second.
    thread::sleep(Duration::from_millis(1500));

    assert!(service.is_running(), "the request was for another instance");
    assert!(stop_instance(&paths));
    assert_eq!(service.exit(), Exit::Success);
}

// Mistake caught: a database that another process holds for longer than one wait ending the
// service, which the system answers with a restart loop (or, worse, with none), when it only needs
// to try again.
#[test]
#[cfg_attr(miri, ignore)]
fn a_database_that_is_busy_for_longer_than_one_wait_is_tried_again_not_given_up() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    fs::create_dir_all(paths.data_dir()).unwrap();
    drop(Store::open(paths.database()).unwrap());
    let other = rusqlite::Connection::open(paths.database()).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut fakes = Fakes::begin();
    let saver = fakes.job("saver", 1, true, &[]);
    let service = Service::start(&paths, fakes.into_jobs());

    // One wait for the database lasts five seconds.
    thread::sleep(Duration::from_millis(6500));
    assert!(
        service.is_running(),
        "the service gave up on a database that was only busy"
    );
    other.execute_batch("COMMIT").unwrap();
    drop(other);

    wait_until_running(&saver);
    assert!(stop_instance(&paths));
    assert_eq!(service.exit(), Exit::Success);
}

// Mistake caught: storage that fails under a job that the service cannot do without leaving the
// service running without recording anything, or ending it with a code that the system answers
// with a restart, or ending it without the usual stop, which leaves what the other jobs hold.
#[test]
#[cfg_attr(miri, ignore)]
fn storage_that_fails_under_an_essential_job_ends_the_service_with_the_storage_exit_code() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let mut fakes = Fakes::begin();
    let _broken = fakes.job("broken", 1, true, &[Step::NotADatabase]);
    let steady = fakes.job("steady", 1, true, &[]);
    let service = Service::start(&paths, fakes.into_jobs());

    assert_eq!(service.exit(), Exit::Storage);
    assert!(
        steady.finished(),
        "the other jobs were stopped the usual way"
    );
}

// Mistake caught: a second instance starting and writing the same database, or exiting with a code
// that the service manager would answer with a restart, which would loop for as long as the first
// instance runs.
#[test]
#[cfg_attr(miri, ignore)]
fn a_second_instance_exits_as_already_running_and_changes_nothing() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    fs::create_dir_all(paths.data_dir()).unwrap();
    let first = fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(paths.lock_file())
        .unwrap();
    first.try_lock().unwrap();

    let exit = run_and_wait(paths.clone());

    assert_eq!(exit, Exit::AlreadyRunning);
    assert!(!paths.database().exists(), "the database was not touched");
}

// Mistake caught: a database that cannot be used leaving the service running without recording
// anything, or ending with the general failure code, which the service manager answers with
// endless restarts instead of waiting for a person.
#[test]
#[cfg_attr(miri, ignore)]
fn a_database_that_cannot_be_used_ends_the_service_with_the_storage_exit_code() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    fs::create_dir_all(paths.data_dir()).unwrap();
    fs::write(
        paths.database(),
        "this is not a database, it is a note that someone left in the data folder".repeat(20),
    )
    .unwrap();

    let exit = run_and_wait(paths);

    assert_eq!(exit, Exit::Storage);
}
