//! The daemon: the service that reads the machine, keeps its history and shares it.
//!
//! The daemon has one contract on every system. Everything it does continuously is a [`Job`] run by
//! the one [`Supervisor`], which owns the schedule, the time limits, the restarts and the status;
//! the life cycle around the jobs is the same on every system too:
//!
//! 1. **Start:** take the single instance lock, load the configuration, open and migrate storage,
//!    note how the previous run ended, start the jobs. A second instance exits with
//!    [`Exit::AlreadyRunning`] and changes nothing.
//! 2. **Run:** the heartbeat job writes a heartbeat and publishes the state of the service and of
//!    every job.
//! 3. **Stop:** one path for Ctrl+C, `SIGTERM`, the end of a Windows session and `service stop`:
//!    cancel the jobs, let each finish, close the open sessions, save and mark the shutdown as clean.
//!    The whole stop takes at most ten seconds, after which the service exits and the next start
//!    recovers what was left.
//!
//! A failure of storage that cannot be recovered ends the service with [`Exit::Storage`]. Any other
//! failure stays inside the job it happened in.

mod blocking;
mod convert;
pub mod job;
mod jobs;
mod lock;
mod signals;
pub mod source;
pub mod supervisor;
pub mod update;
pub mod wake;

use std::sync::Arc;
use std::time::{Duration, Instant};

use time::OffsetDateTime;
use tokio::sync::watch;

pub use job::{BoxFuture, Clock, Context, Job, JobError, JobSpec, SystemClock};
pub use source::StoreSource;
pub use supervisor::{
    Fatal, JobReport, Sanitizer, StopReport, Supervisor, SupervisorConfig, daemon_state,
    retry_delay,
};

use self::blocking::{Blocking, offload};
use self::lock::{InstanceLock, LockError};
use self::signals::Signals;
use self::update::{Start, Updater};
use crate::collect::Redactor;
use crate::config::Config;
use crate::exit::Exit;
use crate::logging;
use crate::paths::Paths;
use crate::service;
use crate::store::{JobStatus, Lifecycle, PreviousRun, Store, StoreError};

/// The version of this build, which the executables report with `--version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The longest a stop takes, from the first reason to stop to the exit.
const STOP_LIMIT: Duration = Duration::from_secs(10);

/// How much of that the jobs get to finish; the rest is for saving the last state and exiting.
const STOP_BUDGET: Duration = Duration::from_secs(8);

/// The least time left for saving the last state, whatever the jobs took.
const LEAST_SAVE: Duration = Duration::from_millis(500);

/// How long the runtime waits for blocking work that is still running when the service ends.
const RUNTIME_GRACE: Duration = Duration::from_millis(500);

/// Runs the service in this process until it is asked to stop, and says how it ended.
///
/// The caller sets up logging first ([`logging::init_daemon`] or [`logging::init_cli`]). Returns
/// [`Exit::AlreadyRunning`] when another instance holds the lock, [`Exit::Storage`] when the
/// database cannot be used, and [`Exit::Success`] after a stop that was asked for. An update that
/// put a new copy in place restarts the service through the system, which ends this process.
#[must_use]
pub fn run(paths: Paths, config: Config) -> Exit {
    match InstanceLock::acquire(&paths) {
        Ok(lock) => serve(&paths, config, lock),
        Err(error) => lock_exit(&error),
    }
}

/// Runs the service as the executable `hostspired` does: takes the lock, loads the configuration,
/// sets up the log file and then runs like [`run`]. An invalid configuration is logged and ends
/// the process with [`Exit::Configuration`].
#[must_use]
pub fn run_service(paths: Paths) -> Exit {
    let lock = match InstanceLock::acquire(&paths) {
        Ok(lock) => lock,
        Err(error) => return lock_exit(&error),
    };
    match Config::load(&paths) {
        Ok(config) => {
            logging::init_daemon(&paths, &config);
            serve(&paths, config, lock)
        }
        Err(error) => {
            logging::init_daemon(&paths, &Config::default());
            tracing::error!(%error, "the configuration cannot be used; the service does not start");
            Exit::Configuration
        }
    }
}

fn lock_exit(error: &LockError) -> Exit {
    match error {
        LockError::AlreadyRunning => {
            tracing::error!("another instance of the service is running");
            Exit::AlreadyRunning
        }
        LockError::Unusable(error) => {
            tracing::error!(%error, "the data folder cannot be used; check that it is writable");
            Exit::Storage
        }
    }
}

/// How the life cycle ended.
struct Ended {
    exit: Exit,
    /// A new copy of the executable is in place and the system must start the service again.
    restart: bool,
}

impl Ended {
    fn of(exit: Exit) -> Ended {
        Ended {
            exit,
            restart: false,
        }
    }
}

/// Whether every job that the service cannot do without has worked once, which is when the service
/// leaves `starting`. A job that fails for a reason of this machine, such as a log that cannot be
/// read, keeps the service `degraded` for ever, and must not make an update count as failed.
fn essential_jobs_worked(reports: &[JobReport]) -> bool {
    reports
        .iter()
        .filter(|report| report.essential)
        .all(|report| report.last_success.is_some())
}

/// Why the service stops.
enum Reason {
    Signal(&'static str),
    Fatal(Fatal),
    Restart,
}

/// Runs the life cycle on a runtime of its own, then ends the process's work in order: the runtime,
/// then the lock, then the restart that an update asks for.
fn serve(paths: &Paths, config: Config, lock: InstanceLock) -> Exit {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(16)
        .thread_name("hostspire")
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "the runtime of the service cannot start");
            return Exit::Failure;
        }
    };
    let ended = runtime.block_on(lifecycle(paths, config));
    runtime.shutdown_timeout(RUNTIME_GRACE);
    drop(lock);
    if !ended.restart {
        return ended.exit;
    }
    match hostspire_platform::restart_self(service::NAME) {
        Ok(()) => Exit::Success,
        Err(error) => {
            tracing::error!(%error, "the system cannot restart the service; it ends so that the system starts it again");
            Exit::Failure
        }
    }
}

/// Start, run and stop.
async fn lifecycle(paths: &Paths, config: Config) -> Ended {
    let mut signals = match Signals::new() {
        Ok(signals) => signals,
        Err(error) => {
            tracing::error!(%error, "the service cannot listen for the signals that stop it");
            return Ended::of(Exit::Failure);
        }
    };
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let redactor = Redactor::for_this_machine();
    let sanitize: Sanitizer = {
        let redactor = redactor.clone();
        Arc::new(move |text: &str| redactor.text(text))
    };

    // Storage, and how the previous run ended.
    let database = paths.database();
    let started = clock.now();
    let opened = offload(move || -> Result<(Store, PreviousRun), StoreError> {
        let mut store = Store::open(&database)?;
        let boot = hostspire_platform::boot_time().unwrap_or(OffsetDateTime::UNIX_EPOCH);
        let previous = store.start_run(started, boot)?;
        Ok((store, previous))
    })
    .await;
    let (store, previous) = match opened {
        Ok(Ok(opened)) => opened,
        Ok(Err(error)) => {
            tracing::error!(error = %sanitize(&error.to_string()), "storage cannot be opened; the service does not start");
            return Ended::of(Exit::Storage);
        }
        Err(error) => {
            tracing::error!(error = %sanitize(&error.to_string()), "storage cannot be opened; the service does not start");
            return Ended::of(Exit::Failure);
        }
    };
    let store = Blocking::new(store);
    match previous {
        PreviousRun::First => tracing::info!("this is the first run"),
        PreviousRun::Clean => tracing::info!("the previous run ended cleanly"),
        PreviousRun::ServiceKilled { .. } => {
            tracing::warn!(
                "the previous run was ended without a clean shutdown, and the machine kept running"
            );
        }
        PreviousRun::MachineWentDown { .. } => {
            tracing::warn!("the machine went down during the previous run");
        }
    }

    // A new copy gets two starts to leave `starting`, or the previous one comes back.
    let updater = if update::is_registered_copy(paths) {
        match Updater::new(paths, VERSION) {
            Ok(updater) => Some(Arc::new(updater)),
            Err(error) => {
                tracing::warn!(%error, "updates are off for this run");
                None
            }
        }
    } else {
        None
    };
    if let Some(updater) = &updater {
        let checking = Arc::clone(updater);
        match offload(move || checking.starting()).await {
            Ok(Ok(Start::Normal)) => {}
            Ok(Ok(Start::Trial { attempt })) => {
                tracing::info!(
                    attempt,
                    "this copy was just installed and must reach running"
                );
            }
            Ok(Ok(Start::RolledBack { failed, restored })) => {
                tracing::warn!(%failed, %restored, "the new version did not start; the previous one is back");
                let event = update::rolled_back_event(&failed, &restored, clock.now());
                let at = clock.now();
                let saved = store
                    .run(move |store| -> Result<(), StoreError> {
                        store.record_events(&[event], None)?;
                        store.finish_run(at)
                    })
                    .await;
                if !matches!(saved, Ok(Ok(()))) {
                    tracing::warn!("the return to the previous version could not be recorded");
                }
                return Ended {
                    exit: Exit::Success,
                    restart: true,
                };
            }
            Ok(Err(error)) => tracing::warn!(%error, "the state of the update cannot be used"),
            Err(error) => tracing::warn!(%error, "the state of the update cannot be used"),
        }
    }

    // The jobs.
    let (reports_sender, reports) = watch::channel(Vec::new());
    let built = jobs::build(jobs::Wiring {
        paths: paths.clone(),
        config,
        redactor,
        updater: updater.clone(),
        reports: reports.clone(),
    });
    let mut restart = built.restart;
    let supervisor = Supervisor::start(
        built.jobs,
        SupervisorConfig {
            clock: Arc::clone(&clock),
            sanitize: Arc::clone(&sanitize),
            reports: reports_sender,
        },
    );
    tracing::info!(version = VERSION, "the service started");

    // Run until something asks it to stop.
    let mut watched = reports.clone();
    let mut confirmed = updater.is_none();
    let reason = loop {
        tokio::select! {
            signal = signals.recv() => break Reason::Signal(signal),
            fatal = supervisor.fatal() => break Reason::Fatal(fatal),
            Some(jobs::Restart) = restart.recv() => break Reason::Restart,
            changed = watched.changed(), if !confirmed => {
                if changed.is_err() {
                    confirmed = true;
                } else if essential_jobs_worked(&watched.borrow()) {
                    confirmed = true;
                    if let Some(updater) = &updater {
                        let confirming = Arc::clone(updater);
                        match offload(move || confirming.confirm()).await {
                            Ok(Ok(true)) => tracing::info!("the new version works"),
                            Ok(Ok(false)) => {}
                            Ok(Err(error)) => tracing::warn!(%error, "the state of the update cannot be saved"),
                            Err(error) => tracing::warn!(%error, "the state of the update cannot be saved"),
                        }
                    }
                }
            }
        }
    };
    let (exit, restart_wanted) = match &reason {
        Reason::Signal(name) => {
            tracing::info!(signal = *name, "the service is stopping");
            (Exit::Success, false)
        }
        Reason::Restart => {
            tracing::info!("the service is stopping to run the new version");
            (Exit::Success, true)
        }
        Reason::Fatal(fatal) => {
            tracing::error!(job = fatal.job, error = %fatal.error, "storage failed; the service is stopping");
            (Exit::Storage, false)
        }
    };

    // Stop: one path for every reason.
    let stopping = Instant::now();
    let stopped = supervisor.stop(STOP_BUDGET).await;
    for job in &stopped.unfinished {
        tracing::warn!(job = *job, "a job did not finish in time and was ended");
    }
    let statuses: Vec<JobStatus> = reports.borrow().iter().map(JobReport::to_status).collect();
    let clean = stopped.unfinished.is_empty() && stopped.finish_errors.is_empty();
    let left = STOP_LIMIT
        .saturating_sub(stopping.elapsed())
        .max(LEAST_SAVE);
    let at = clock.now();
    let saved = tokio::time::timeout(
        left,
        store.run(move |store| -> Result<(), StoreError> {
            for status in &statuses {
                store.set_job(status)?;
            }
            if clean {
                store.finish_run(at)
            } else {
                store.set_state(Lifecycle::Stopped, at)
            }
        }),
    )
    .await;
    match saved {
        Ok(Ok(Ok(()))) => tracing::info!(clean, "the service stopped"),
        Ok(Ok(Err(error))) => {
            tracing::warn!(error = %sanitize(&error.to_string()), "the last state could not be saved");
        }
        Ok(Err(error)) => {
            tracing::warn!(error = %sanitize(&error.to_string()), "the last state could not be saved");
        }
        Err(_) => tracing::warn!("saving the last state took too long; the next start recovers"),
    }
    Ended {
        exit,
        restart: restart_wanted,
    }
}
