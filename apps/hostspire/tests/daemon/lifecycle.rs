//! The life cycle: what starting the service does when it cannot go on.
//!
//! Stopping and everything after a start that works run on real signals, which a test must not
//! send to its own process; the supervisor tests cover that part with paused time.

use std::fs;
use std::sync::mpsc;
use std::time::Duration;

use hostspire::config::Config;
use hostspire::daemon;
use hostspire::exit::Exit;
use hostspire::paths::Paths;

/// Runs the daemon on a thread of its own and waits for its answer for a minute. If it does not
/// come the daemon is running, which no test here expects, and the test fails instead of hanging.
fn run_and_wait(paths: Paths) -> Exit {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(daemon::run(paths, Config::default()));
    });
    receiver
        .recv_timeout(Duration::from_secs(60))
        .expect("the daemon ended")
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
