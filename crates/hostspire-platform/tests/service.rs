//! The conformance suite of the service interface: the same steps and the same expected results
//! on every system, through the public functions only.
//!
//! It registers a real per-user service under its own test name, so every test is ignored by
//! default; CI runs them on a disposable machine of each system with `cargo test -- --ignored`.
//! The steps share one registration name and therefore run as one test, and the registration is
//! removed when the test ends, whatever its outcome. Never run it on a machine that is in use.
//!
//! The service runs a copy of this very executable, told to sleep, from a temporary folder, as the
//! daemon runs its own copy from the data folder. Processes are found through the
//! sampler of the crate, which opens no process for more than its image path, and killed by
//! process id with the system's own tool.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, UNIX_EPOCH};

use hostspire_platform::{
    InstallOutcome, Registration, RunState, Sampler, SamplerConfig, ServiceError, ServiceSpec,
    hold, install, replace_executable, restart_self, restore_executable, start, status, stop,
    uninstall,
};

const NAME: &str = "hostspire-conformance-test";
/// Tells the copy that the service runs to sleep. To the test harness it is one more filter.
const SLEEP: &str = "sleep-as-the-service";
/// The file name of the service's own copy, which is also the name of its process. Linux keeps only
/// 15 characters of a process name.
const PROGRAM: &str = if cfg!(windows) {
    "hostspire-test.exe"
} else {
    "hostspire-test"
};
/// Modification times that tell the two versions of the program apart, because a rename keeps
/// them: the old program and the update.
const OLD_VERSION: u64 = 1_000_000_000;
const NEW_VERSION: u64 = 1_100_000_000;
/// A restart after a failure takes 30 s, or a minute where the system cannot be faster.
const RECOVERY: Duration = Duration::from_secs(150);
const PATIENCE: Duration = Duration::from_secs(60);

/// The registration of the sleeper. The variant differs in its arguments, so that it counts as
/// another registration but runs just the same.
fn service_spec(program: &Path, variant: bool) -> ServiceSpec {
    let mut arguments = vec![
        "--exact".to_owned(),
        "the_program_of_the_service".to_owned(),
        SLEEP.to_owned(),
    ];
    if variant {
        arguments.push("variant".to_owned());
    }
    ServiceSpec {
        name: NAME.to_owned(),
        program: program.to_path_buf(),
        arguments,
        description: "Hostspire conformance test".to_owned(),
    }
}

/// What the service runs: this executable, which sleeps when it is told to and passes otherwise.
#[test]
fn the_program_of_the_service() {
    if std::env::args().any(|argument| argument == SLEEP) {
        std::thread::sleep(Duration::from_secs(24 * 60 * 60));
    }
}

/// Copies this executable into `folder` under the name of the service's own copy.
fn place_program(folder: &Path) -> io::Result<PathBuf> {
    let program = folder.join(PROGRAM);
    std::fs::copy(std::env::current_exe()?, &program)?;
    Ok(program)
}

fn stamp(path: &Path, seconds: u64) -> io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
}

fn stamped(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

/// Removes the registration when the suite ends, whatever the outcome.
struct Cleanup;

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = uninstall(NAME);
    }
}

/// Waits for `condition`, and fails with what the system says about the service.
fn wait_until(what: &str, timeout: Duration, mut condition: impl FnMut() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(
            started.elapsed() < timeout,
            "timed out waiting for {what}\n{}",
            system_view()
        );
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// What the system's own tool says about the service, for the message of a failure.
fn system_view() -> String {
    let (program, arguments) = if cfg!(windows) {
        ("schtasks.exe", format!("/Query /V /FO LIST /TN {NAME}"))
    } else if cfg!(target_os = "macos") {
        (
            "/bin/sh",
            format!(
                "launchctl print gui/$(id -u)/{NAME}; ps -axo pid,ppid,state,comm | grep hostspire"
            ),
        )
    } else {
        (
            "/bin/sh",
            format!("systemctl --user status {NAME}; ps -eo pid,ppid,state,comm | grep hostspire"),
        )
    };
    let mut command = Command::new(program);
    if cfg!(windows) {
        command.args(arguments.split(' '));
    } else {
        command.args(["-c", &arguments]);
    }
    command.output().map_or_else(
        |error| error.to_string(),
        |output| String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

/// Process ids of the suite's program.
fn sleepers(sampler: &mut Sampler) -> Vec<u32> {
    sampler
        .tick()
        .processes
        .iter()
        .filter(|process| process.name.eq_ignore_ascii_case(PROGRAM))
        .map(|process| process.pid)
        .collect()
}

/// Ends a process of this suite, and what it started, by id.
fn kill(pid: u32) {
    let id = pid.to_string();
    let _ = if cfg!(windows) {
        Command::new("taskkill")
            .args(["/F", "/T", "/PID", &id])
            .output()
    } else {
        Command::new("kill").args(["-9", &id]).output()
    };
}

fn run_state(spec: &ServiceSpec) -> RunState {
    status(spec).map_or(RunState::Stopped, |status| status.run)
}

/// Install, start, status, kill and recover, update and restore while running, stop cleanly,
/// install again, uninstall.
#[test]
#[ignore = "registers a real per-user service; CI runs it on disposable machines"]
fn the_real_mechanism_follows_the_registration_contract() {
    let folder = tempfile::tempdir().expect("a temporary folder");
    let program = place_program(folder.path()).expect("the service's own copy");
    stamp(&program, OLD_VERSION).expect("a version stamp");
    let spec = service_spec(&program, false);
    let _cleanup = Cleanup;
    let mut sampler = Sampler::new(SamplerConfig::default());
    uninstall(NAME).expect("a clean start");
    let absent = status(&spec).expect("status");
    assert_eq!(absent.registration, Registration::NotInstalled);
    assert!(!absent.program_exists);

    // Install registers without starting, and installing twice changes nothing.
    assert_eq!(install(&spec).expect("install"), InstallOutcome::Created);
    assert_eq!(
        install(&spec).expect("install again"),
        InstallOutcome::Unchanged
    );
    let first = status(&spec).expect("status");
    assert_eq!(
        (first.registration, first.run, first.program_exists),
        (Registration::Current, RunState::Stopped, true)
    );
    assert!(
        sleepers(&mut sampler).is_empty(),
        "install must not start the program"
    );

    // Start and observe.
    start(NAME).expect("start");
    wait_until("the program to run", PATIENCE, || {
        run_state(&spec) == RunState::Running
    });

    // A changed registration is updated, is reported stale against the old one, and the
    // program keeps running.
    let changed = service_spec(&program, true);
    assert_eq!(install(&changed).expect("update"), InstallOutcome::Updated);
    assert!(matches!(
        status(&spec).expect("status").registration,
        Registration::Stale { .. }
    ));
    assert_eq!(install(&spec).expect("restore"), InstallOutcome::Updated);
    wait_until("the program to run after the update", PATIENCE, || {
        run_state(&spec) == RunState::Running
    });

    // Kill it: the system restarts it after a failure.
    let killed = sleepers(&mut sampler);
    assert!(
        !killed.is_empty(),
        "the running program is not found by its name"
    );
    for pid in &killed {
        kill(*pid);
    }
    wait_until("the program to be restarted", RECOVERY, || {
        let now = sleepers(&mut sampler);
        !now.is_empty() && now.iter().all(|pid| !killed.contains(pid))
    });

    // Update: put a new executable at the path of the one that runs, keep the previous one, and
    // restart from the contract. Both files keep the stamp of their version through the renames.
    let new = folder.path().join("update-new");
    let kept = folder.path().join("update-kept");
    std::fs::copy(&program, &new).expect("a new version");
    stamp(&new, NEW_VERSION).expect("a version stamp");
    replace_executable(&program, &new, &kept).expect("replace the running executable");
    assert_eq!(
        stamped(&program),
        Some(NEW_VERSION),
        "the update took the name"
    );
    assert_eq!(
        stamped(&kept),
        Some(OLD_VERSION),
        "the previous one is kept"
    );
    assert!(!new.exists(), "the update file was renamed, not copied");
    assert_eq!(
        run_state(&spec),
        RunState::Running,
        "the old copy keeps running"
    );

    // The status reports a registered program that is missing, and only then.
    let aside = folder.path().join("update-aside");
    std::fs::rename(&program, &aside).expect("the program goes missing");
    let missing = status(&spec).expect("status");
    assert_eq!(missing.registration, Registration::Current);
    assert!(
        !missing.program_exists,
        "a missing program must be reported"
    );
    std::fs::rename(&aside, &program).expect("the program comes back");
    assert!(status(&spec).expect("status").program_exists);

    // The restart is one request of the system: a new process runs the new copy under the same
    // registration, and a deliberate restart is not a failure.
    let before = sleepers(&mut sampler);
    restart_self(NAME).expect("restart from inside the contract");
    wait_until("a new process after the restart", RECOVERY, || {
        let now = sleepers(&mut sampler);
        !now.is_empty() && now.iter().all(|pid| !before.contains(pid))
    });
    let restarted = status(&spec).expect("status");
    assert_eq!(restarted.registration, Registration::Current);
    assert_ne!(restarted.run, RunState::Failed);

    // Go back to the previous copy, which swaps the files, and restart on it.
    restore_executable(&program, &kept).expect("restore the previous executable");
    assert_eq!(
        stamped(&program),
        Some(OLD_VERSION),
        "the previous one is back"
    );
    assert_eq!(
        stamped(&kept),
        Some(NEW_VERSION),
        "the replaced one is kept"
    );
    let before = sleepers(&mut sampler);
    restart_self(NAME).expect("restart on the restored copy");
    wait_until("a new process after the restore", RECOVERY, || {
        let now = sleepers(&mut sampler);
        !now.is_empty() && now.iter().all(|pid| !before.contains(pid))
    });

    // Holding a service leaves the program running. Windows, which would start it every minute, does
    // not start it again after it ends, until `start`; the other systems have nothing to hold. The
    // status goes by the instances, because a task that is disabled while one runs says `Disabled`.
    assert_eq!(hold(NAME).expect("hold"), cfg!(windows));
    assert!(!hold(NAME).expect("hold again"), "it is held already");
    assert_eq!(
        run_state(&spec),
        RunState::Running,
        "a service that is held goes on running"
    );
    #[cfg(windows)]
    {
        for pid in sleepers(&mut sampler) {
            kill(pid);
        }
        std::thread::sleep(Duration::from_secs(75));
        assert!(
            sleepers(&mut sampler).is_empty(),
            "a service that is held is not started by its trigger"
        );
        start(NAME).expect("start after the hold");
        wait_until("the program to run after the hold", PATIENCE, || {
            run_state(&spec) == RunState::Running
        });
    }

    // Stop cleanly and stay stopped.
    stop(NAME).expect("stop");
    wait_until("the program to stop", PATIENCE, || {
        run_state(&spec) != RunState::Running
    });
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(
        run_state(&spec),
        RunState::Stopped,
        "a stopped service stays stopped, and a stop on purpose is not a failure"
    );
    assert!(sleepers(&mut sampler).is_empty());

    // Uninstall removes the registration; operations on it then say it is missing.
    uninstall(NAME).expect("uninstall");
    assert_eq!(
        status(&spec).expect("status").registration,
        Registration::NotInstalled
    );
    assert!(matches!(start(NAME), Err(ServiceError::NotInstalled)));
    assert!(matches!(
        restart_self(NAME),
        Err(ServiceError::NotInstalled)
    ));
}
