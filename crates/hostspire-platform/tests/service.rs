//! The conformance suite of the service interface: the same steps and the same expected results
//! on every system, through the public functions only.
//!
//! It registers a real per-user service under its own test name, so every test is ignored by
//! default; CI runs them on a disposable machine of each system with `cargo test -- --ignored`.
//! The tests share one registration name and therefore run as one test, and the registration is
//! removed when the test ends, whatever its outcome.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use hostspire_platform::{
    InstallOutcome, Registration, RunState, ServiceError, ServiceSpec, install, start, status,
    stop, uninstall,
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const NAME: &str = "hostspire-conformance-test";
/// A number of seconds that only this suite's sleeping program uses, to find its process.
const MARKER: &str = "86311";
/// A restart after a failure takes 30 s, or a minute where the system cannot be faster.
const RECOVERY: Duration = Duration::from_secs(150);
const PATIENCE: Duration = Duration::from_secs(60);

fn spec(extra: &[&str]) -> ServiceSpec {
    let (program, mut arguments): (PathBuf, Vec<String>) = if cfg!(windows) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
        (
            PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
            [
                "-NoProfile",
                "-WindowStyle",
                "Hidden",
                "-Command",
                "Start-Sleep",
                "-Seconds",
                MARKER,
            ]
            .map(str::to_owned)
            .to_vec(),
        )
    } else {
        (PathBuf::from("/bin/sleep"), vec![MARKER.to_owned()])
    };
    arguments.extend(extra.iter().map(|argument| (*argument).to_owned()));
    ServiceSpec {
        name: NAME.to_owned(),
        program,
        arguments,
        description: "Hostspire conformance test".to_owned(),
    }
}

/// Removes the registration when the suite ends, whatever the outcome.
struct Cleanup;

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = uninstall(NAME);
    }
}

fn wait_until(what: &str, timeout: Duration, mut condition: impl FnMut() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn processes() -> System {
    let mut system = System::new().expect("the process list is readable");
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    system
}

/// Process ids of the suite's sleeping program.
fn sleepers() -> Vec<u32> {
    processes()
        .processes()
        .values()
        .filter(|process| {
            process
                .cmd()
                .iter()
                .any(|part| part.to_string_lossy() == MARKER)
        })
        .map(|process| process.pid().as_u32())
        .collect()
}

fn run_state(spec: &ServiceSpec) -> RunState {
    status(spec).expect("status").run
}

/// Install, start, status, kill and recover, stop cleanly, install again, uninstall.
#[test]
#[ignore = "registers a real per-user service; CI runs it on disposable machines"]
fn the_real_mechanism_follows_the_registration_contract() {
    let spec = spec(&[]);
    let _cleanup = Cleanup;
    uninstall(NAME).expect("a clean start");
    assert_eq!(
        status(&spec).expect("status").registration,
        Registration::NotInstalled
    );

    // Install registers without starting, and installing twice changes nothing.
    assert_eq!(install(&spec).expect("install"), InstallOutcome::Created);
    assert_eq!(
        install(&spec).expect("install again"),
        InstallOutcome::Unchanged
    );
    let first = status(&spec).expect("status");
    assert_eq!(
        (first.registration, first.run),
        (Registration::Current, RunState::Stopped)
    );
    assert!(sleepers().is_empty(), "install must not start the program");

    // Start and observe.
    start(NAME).expect("start");
    wait_until("the program to run", PATIENCE, || {
        run_state(&spec) == RunState::Running
    });

    // A changed registration is updated, is reported stale against the old one, and the
    // program keeps running.
    let changed = self::spec(&["0"]);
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
    let killed = sleepers();
    assert!(
        !killed.is_empty(),
        "the running program is not found by its marker"
    );
    let system = processes();
    for pid in &killed {
        if let Some(process) = system.process(Pid::from_u32(*pid)) {
            process.kill();
        }
    }
    wait_until("the program to be restarted", RECOVERY, || {
        let now = sleepers();
        !now.is_empty() && now.iter().all(|pid| !killed.contains(pid))
    });

    // Stop cleanly and stay stopped.
    stop(NAME).expect("stop");
    wait_until("the program to stop", PATIENCE, || {
        run_state(&spec) != RunState::Running
    });
    std::thread::sleep(Duration::from_secs(5));
    assert_ne!(
        run_state(&spec),
        RunState::Running,
        "a stopped service must stay stopped"
    );
    assert!(sleepers().is_empty());

    // Uninstall removes the registration; operations on it then say it is missing.
    uninstall(NAME).expect("uninstall");
    assert_eq!(
        status(&spec).expect("status").registration,
        Registration::NotInstalled
    );
    assert!(matches!(start(NAME), Err(ServiceError::NotInstalled)));
}
