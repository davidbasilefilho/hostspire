//! The daemon: the service that reads the machine, keeps its history and shares it.
//!
//! The daemon has one contract on every system. Everything it does continuously is a [`Job`] run by
//! the one [`Supervisor`], which owns the schedule, the time limits, the restarts and the status;
//! the life cycle around the jobs is the same on every system too:
//!
//! 1. **Start:** take the single instance lock and count the start for the update that may be on
//!    trial (so that a start that fails at any later point still counts), load the configuration,
//!    open and migrate storage, note how the previous run ended, start the jobs. A second instance
//!    exits with [`Exit::AlreadyRunning`] and changes nothing. A database that another process
//!    holds is tried again for a minute and a half.
//! 2. **Run:** the heartbeat job writes a heartbeat and publishes the state of the service and of
//!    every job. A new copy of the executable is confirmed when every essential job has worked once.
//! 3. **Stop:** one path for a signal, the request that `service stop` writes (see [`stop`]), the
//!    end of the session of the user and an update: cancel the jobs, let each essential one finish,
//!    close the open sessions, save and mark the shutdown as clean. The whole stop takes at most ten
//!    seconds, or four when the session ends, because Windows ends a program without a window five
//!    seconds after it hears of the end. The next start recovers what was left.
//!
//! Only storage that cannot be used at all ends the service, with [`Exit::Storage`], and only when
//! an essential job meets it: a database that is busy, a job that fails and a row that cannot be
//! read stay inside the job they happened in. A job whose steps keep exceeding their time limit
//! restarts the service, at most once an hour.

mod blocking;
mod convert;
pub mod job;
mod jobs;
mod lock;
mod signals;
pub mod source;
pub mod stop;
pub mod supervisor;
pub mod update;
pub mod wake;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use time::OffsetDateTime;
use tokio::sync::{mpsc, watch};

pub use job::{BoxFuture, Clock, Context, Job, JobError, JobSpec, SystemClock};
pub use source::StoreSource;
pub use supervisor::{
    Fatal, JobReport, Sanitizer, StopReport, Stuck, Supervisor, SupervisorConfig, daemon_state,
    retry_after, retry_delay,
};

use self::blocking::{Blocking, offload};
use self::job::{is_of_the_disk, unusable};
use self::lock::{InstanceLock, LockError};
use self::stop::{Cause, Limits, Stops};
use self::update::{Start, UpdateError, Updater};
use crate::collect::Redactor;
use crate::config::Config;
use crate::exit::Exit;
use crate::logging;
use crate::paths::{Paths, replace_private};
use crate::service;
use crate::store::{JobStatus, Lifecycle, PreviousRun, Store, StoreError};

/// The version of this build, which the executables report with `--version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The least time left for saving the last state, whatever the jobs took.
const LEAST_SAVE: Duration = Duration::from_millis(500);

/// How long the runtime waits for blocking work that is still running when the service ends. It
/// counts in the time of a stop.
const RUNTIME_GRACE: Duration = Duration::from_millis(500);

/// How long a database that another process holds is tried again when the service starts, before
/// the service ends with a code that the system starts again.
const STORAGE_PATIENCE: Duration = Duration::from_secs(90);

/// The wait before the first new try to open a busy database, which doubles up to the next.
const FIRST_OPEN_RETRY: Duration = Duration::from_secs(1);

/// The longest wait between two tries to open a busy database.
const LONGEST_OPEN_RETRY: Duration = Duration::from_secs(15);

/// The least time between two restarts that a stuck job causes.
const WATCHDOG_PERIOD: time::Duration = time::Duration::hours(1);

/// Runs the service in this process until it is asked to stop, and says how it ended.
///
/// The caller sets up logging first ([`logging::init_daemon`] or [`logging::init_cli`]). Returns
/// [`Exit::AlreadyRunning`] when another instance holds the lock, [`Exit::Storage`] when the
/// database cannot be used, and [`Exit::Success`] after a stop that was asked for. An update that
/// put a new copy in place restarts the service through the system, which ends this process.
#[must_use]
pub fn run(paths: Paths, config: Config) -> Exit {
    match InstanceLock::acquire(&paths) {
        Ok(lock) => {
            let beginning = begin(&paths);
            serve(&paths, Work::Service { config }, lock, beginning)
        }
        Err(error) => lock_exit(&error),
    }
}

/// Runs the life cycle of the service with `jobs` in place of its own: the lock, storage, the
/// reasons to stop, the stop and the clean mark are the service's, and nothing else is. It is how
/// the life cycle is tested without reading the machine, and how a tool that brings its own jobs
/// runs them under the same rules.
///
/// The caller sets up logging first. Returns as [`run`] does.
#[must_use]
pub fn run_with(paths: Paths, jobs: Vec<Box<dyn Job>>) -> Exit {
    match InstanceLock::acquire(&paths) {
        Ok(lock) => serve(&paths, Work::Given(jobs), lock, Beginning::none()),
        Err(error) => lock_exit(&error),
    }
}

/// Runs the service as the executable `hostspired` does: takes the lock, counts the start for an
/// update that is on trial, loads the configuration, sets up the log file and then runs like
/// [`run`]. An invalid configuration is logged and ends the process with
/// [`Exit::Configuration`], after the previous version has been put back if the new one was on
/// trial.
#[must_use]
pub fn run_service(paths: Paths) -> Exit {
    let lock = match InstanceLock::acquire(&paths) {
        Ok(lock) => lock,
        Err(error) => {
            // Nothing is counted: this process is not the instance that runs.
            logging::init_daemon(&paths, &Config::load(&paths).unwrap_or_default());
            return lock_exit(&error);
        }
    };
    // The start is counted before anything else that can fail.
    let beginning = begin(&paths);
    let loaded = Config::load(&paths);
    logging::init_daemon(&paths, loaded.as_ref().unwrap_or(&Config::default()));
    match loaded {
        Ok(config) => serve(&paths, Work::Service { config }, lock, beginning),
        Err(error) => {
            let error = Redactor::for_this_machine().text(&error.to_string());
            tracing::error!(%error, "the configuration cannot be used; the service does not start");
            let restart = beginning.give_up();
            finish(
                Ended {
                    exit: Exit::Configuration,
                    restart,
                },
                lock,
            )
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
            let error = Redactor::for_this_machine().text(&error.to_string());
            tracing::error!(%error, "the data folder cannot be used; check that it is writable");
            Exit::Storage
        }
    }
}

/// What the life cycle runs.
enum Work {
    /// The jobs of the service, built from the configuration.
    Service { config: Config },
    /// Jobs that the caller brought.
    Given(Vec<Box<dyn Job>>),
}

/// How the start went with respect to an update, counted before anything else.
struct Beginning {
    /// Present when this process is the copy that the service registers.
    updater: Option<Arc<Updater>>,
    start: Result<Start, UpdateError>,
}

impl Beginning {
    /// No update is looked after: a run that is not the registered copy.
    fn none() -> Beginning {
        Beginning {
            updater: None,
            start: Ok(Start::Normal),
        }
    }

    /// Puts the previous copy back, when this copy is on trial, because it met a failure that
    /// another start would not cure. Returns whether the service must restart to run it, which is
    /// also so when this start already put it back.
    fn give_up(&self) -> bool {
        if matches!(self.start, Ok(Start::RolledBack { .. })) {
            return true;
        }
        let Some(updater) = &self.updater else {
            return false;
        };
        give_up(updater)
    }
}

/// Counts this start for the update that may be on trial. A copy that is not the one the service
/// registers has no trial, and a state that cannot be used only switches updates off for this run.
fn begin(paths: &Paths) -> Beginning {
    if !update::is_registered_copy(paths) {
        return Beginning::none();
    }
    match Updater::new(paths, VERSION) {
        Ok(updater) => {
            let start = updater.starting();
            Beginning {
                updater: Some(Arc::new(updater)),
                start,
            }
        }
        Err(error) => Beginning {
            updater: None,
            start: Err(error),
        },
    }
}

/// Puts the previous copy back when `updater`'s copy is on trial. Returns whether it did, in which
/// case the service must restart to run the previous copy.
fn give_up(updater: &Updater) -> bool {
    match updater.roll_back() {
        Ok(Start::RolledBack { failed, restored }) => {
            tracing::warn!(%failed, %restored, "this version cannot work here; the previous one is back");
            true
        }
        Ok(_) => false,
        Err(error) => {
            let error = Redactor::for_this_machine().text(&error.to_string());
            tracing::warn!(%error, "the previous version could not be put back");
            false
        }
    }
}

/// How the life cycle ended.
struct Ended {
    exit: Exit,
    /// A new copy of the executable is in place, or the service is stuck, and the system must start
    /// the service again.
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
    /// Something outside asked.
    Stop(Cause),
    /// An essential job met storage that cannot be used.
    Fatal(Fatal),
    /// A new copy is in place.
    Restart,
    /// A job keeps exceeding its time limit.
    Stuck(&'static str),
}

/// Runs the life cycle on a runtime of its own, then ends the process's work in order: the runtime,
/// then the lock, then the restart that an update or a stuck job asks for.
fn serve(paths: &Paths, work: Work, mut lock: InstanceLock, beginning: Beginning) -> Exit {
    match &beginning.start {
        Ok(Start::Normal) => {}
        Ok(Start::Trial { attempt }) => {
            tracing::info!(
                attempt,
                "this copy was just installed and must reach running"
            );
        }
        Ok(Start::RolledBack { failed, restored }) => {
            tracing::warn!(%failed, %restored, "the new version did not start; the previous one is back");
            return finish(
                Ended {
                    exit: Exit::Success,
                    restart: true,
                },
                lock,
            );
        }
        Err(error) => {
            let error = Redactor::for_this_machine().text(&error.to_string());
            tracing::warn!(%error, "the state of the update cannot be used");
        }
    }
    if let Err(error) = paths.create_private_folders() {
        let error = Redactor::for_this_machine().text(&error.to_string());
        tracing::warn!(%error, "the folders of the service could not be closed to other users");
    }
    let instance = match lock.announce(paths) {
        Ok(instance) => Some(instance),
        Err(error) => {
            let error = Redactor::for_this_machine().text(&error.to_string());
            tracing::warn!(%error, "the service cannot say who it is, so only the system can stop it");
            None
        }
    };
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
            return finish(Ended::of(Exit::Failure), lock);
        }
    };
    let ended = runtime.block_on(lifecycle(paths, work, beginning.updater, instance));
    runtime.shutdown_timeout(RUNTIME_GRACE);
    finish(ended, lock)
}

/// Lets go of the lock, then asks the system to start the service again when that is wanted.
fn finish(ended: Ended, lock: InstanceLock) -> Exit {
    drop(lock);
    if !ended.restart {
        return ended.exit;
    }
    match hostspire_platform::restart_self(service::NAME) {
        Ok(()) => Exit::Success,
        Err(error) => {
            let error = Redactor::for_this_machine().text(&error.to_string());
            tracing::error!(%error, "the system cannot restart the service; it ends so that the system starts it again");
            Exit::Failure
        }
    }
}

/// How opening storage ended.
enum Opened {
    /// Storage is open and the run is started.
    Ready(Box<Store>, PreviousRun),
    /// A reason to stop came first.
    Stop(Cause),
    /// Storage cannot be used at all.
    Unusable {
        /// What is wrong with it.
        error: String,
        /// Whether the disk is the cause, so that another version would meet it too.
        of_the_disk: bool,
    },
    /// Storage could not be opened, for a reason that starting again may cure.
    Failed(String),
}

/// Opens storage and starts the run, trying again for a while when another process holds the
/// database, and giving way to a reason to stop at any time.
async fn open_storage(
    database: PathBuf,
    clock: &Arc<dyn Clock>,
    stops: &mut Stops,
    sanitize: &Sanitizer,
) -> Opened {
    let patience = Instant::now() + STORAGE_PATIENCE;
    let mut delay = FIRST_OPEN_RETRY;
    loop {
        let started = clock.now();
        let path = database.clone();
        let attempt = offload(move || -> Result<(Store, PreviousRun), StoreError> {
            let mut store = Store::open(&path)?;
            let boot = hostspire_platform::boot_time().unwrap_or(OffsetDateTime::UNIX_EPOCH);
            let previous = store.start_run(started, boot)?;
            Ok((store, previous))
        });
        let mut attempt = std::pin::pin!(attempt);
        let result = tokio::select! {
            result = &mut attempt => result,
            cause = stops.recv() => {
                // The attempt cannot be ended. A run that it starts is closed within the limit of
                // the stop, so that the next start does not take this stop for a crash.
                let deadline = tokio::time::Instant::now()
                    + cause.limits().total.saturating_sub(RUNTIME_GRACE);
                let closing = async {
                    if let Ok(Ok((mut store, _))) = (&mut attempt).await {
                        let at = clock.now();
                        let _ = offload(move || store.finish_run(at)).await;
                    }
                };
                let _ = tokio::time::timeout_at(deadline, closing).await;
                return Opened::Stop(cause);
            }
        };
        match result {
            Ok(Ok((store, previous))) => return Opened::Ready(Box::new(store), previous),
            Ok(Err(error)) if error.is_transient() && Instant::now() + delay <= patience => {
                tracing::warn!(
                    retry_in_seconds = delay.as_secs(),
                    "the database is in use by another process; trying again"
                );
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    cause = stops.recv() => return Opened::Stop(cause),
                }
                delay = (delay * 2).min(LONGEST_OPEN_RETRY);
            }
            Ok(Err(error)) => {
                let text = sanitize(&error.to_string());
                return if unusable(&error) {
                    Opened::Unusable {
                        error: text,
                        of_the_disk: is_of_the_disk(&error),
                    }
                } else {
                    Opened::Failed(text)
                };
            }
            Err(error) => return Opened::Failed(sanitize(&error.to_string())),
        }
    }
}

/// Whether the hourly limit on restarts of a stuck service allows one now, and notes it when it
/// does. A limit that cannot be written does not allow one: a restart that repeats at once is worse
/// than a job that does not answer.
fn restart_allowed(paths: &Paths, now: OffsetDateTime) -> bool {
    let last = std::fs::read_to_string(paths.watchdog())
        .ok()
        .and_then(|text| text.trim().parse::<i64>().ok())
        .and_then(|seconds| OffsetDateTime::from_unix_timestamp(seconds).ok());
    if last.is_some_and(|last| (now - last).abs() < WATCHDOG_PERIOD) {
        return false;
    }
    replace_private(
        &paths.watchdog(),
        now.unix_timestamp().to_string().as_bytes(),
    )
    .is_ok()
}

/// Start, run and stop.
async fn lifecycle(
    paths: &Paths,
    work: Work,
    updater: Option<Arc<Updater>>,
    instance: Option<String>,
) -> Ended {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let redactor = Redactor::for_this_machine();
    let sanitize: Sanitizer = {
        let redactor = redactor.clone();
        Arc::new(move |text: &str| redactor.text(text))
    };
    let mut stops = match Stops::start(paths, instance, Arc::clone(&sanitize)) {
        Ok(stops) => stops,
        Err(error) => {
            tracing::error!(error = %sanitize(&error.to_string()), "the service cannot listen for what stops it");
            return Ended::of(Exit::Failure);
        }
    };

    // Storage, and how the previous run ended. A stop is heard while it opens.
    let opened = open_storage(paths.database(), &clock, &mut stops, &sanitize).await;
    let (store, previous) = match opened {
        Opened::Ready(store, previous) => (*store, previous),
        Opened::Stop(cause) => {
            tracing::info!(
                reason = cause.describe(),
                "the service stopped before it started"
            );
            return Ended::of(Exit::Success);
        }
        Opened::Unusable { error, of_the_disk } => {
            tracing::error!(%error, "storage cannot be used; the service does not start");
            return Ended {
                exit: Exit::Storage,
                restart: give_up_unless_the_disk(of_the_disk, updater.as_ref()).await,
            };
        }
        Opened::Failed(error) => {
            tracing::error!(%error, "storage cannot be opened; the service ends so that it starts again");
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
    if let Some(updater) = &updater {
        record_return(updater, &store, &clock).await;
    }

    // The jobs.
    let (reports_sender, reports) = watch::channel(Vec::new());
    let (jobs, mut restart) = match work {
        Work::Service { config } => {
            let built = jobs::build(jobs::Wiring {
                paths: paths.clone(),
                config,
                redactor,
                updater: updater.clone(),
                reports: reports.clone(),
            });
            (built.jobs, built.restart)
        }
        Work::Given(jobs) => {
            // Nothing asks a given set of jobs to restart.
            let (_asking, restart) = mpsc::channel(1);
            (jobs, restart)
        }
    };
    let supervisor = Supervisor::start(
        jobs,
        SupervisorConfig {
            clock: Arc::clone(&clock),
            sanitize: Arc::clone(&sanitize),
            reports: reports_sender,
        },
    );
    let mut stuck = supervisor.stuck();
    tracing::info!(version = VERSION, "the service started");

    // Run until something asks it to stop.
    let mut watched = reports.clone();
    let mut confirmed = updater.is_none();
    let reason = loop {
        tokio::select! {
            cause = stops.recv() => break Reason::Stop(cause),
            fatal = supervisor.fatal() => break Reason::Fatal(fatal),
            Some(jobs::Restart) = restart.recv() => break Reason::Restart,
            Ok(()) = stuck.changed() => {
                let found = stuck.borrow_and_update().clone();
                if let Some(Stuck { job, timeouts }) = found {
                    let paths = paths.clone();
                    let now = clock.now();
                    let allowed = offload(move || restart_allowed(&paths, now)).await.unwrap_or(false);
                    if allowed {
                        break Reason::Stuck(job);
                    }
                    tracing::warn!(job, timeouts, "a job does not answer, and the service restarted for that less than an hour ago");
                }
            }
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
                            Ok(Err(error)) => tracing::warn!(error = %sanitize(&error.to_string()), "the state of the update cannot be saved"),
                            Err(error) => tracing::warn!(error = %sanitize(&error.to_string()), "the state of the update cannot be saved"),
                        }
                    }
                }
            }
        }
    };
    let (exit, restart_wanted, limits) = match &reason {
        Reason::Stop(cause) => {
            tracing::info!(reason = cause.describe(), "the service is stopping");
            (Exit::Success, false, cause.limits())
        }
        Reason::Restart => {
            tracing::info!("the service is stopping to run the new version");
            (Exit::Success, true, Limits::NORMAL)
        }
        Reason::Stuck(job) => {
            tracing::error!(
                job = *job,
                "the service is restarting because a job does not answer"
            );
            (Exit::Success, true, Limits::NORMAL)
        }
        Reason::Fatal(fatal) => {
            tracing::error!(job = fatal.job, error = %fatal.error, "storage cannot be used; the service is stopping");
            // A new copy that meets this puts the previous one back: starting again will not cure it.
            // The previous one would meet a fault of the disk just the same.
            let rolled_back = give_up_unless_the_disk(fatal.of_the_disk, updater.as_ref()).await;
            (Exit::Storage, rolled_back, Limits::NORMAL)
        }
    };

    // Stop: one path for every reason.
    let stopping = Instant::now();
    let stopped = supervisor.stop(limits.jobs).await;
    for job in &stopped.unfinished {
        tracing::warn!(job = *job, "a job did not finish in time and was ended");
    }
    for job in &stopped.dropped {
        tracing::debug!(job = *job, "a step that holds nothing unsaved was dropped");
    }
    let statuses: Vec<JobStatus> = reports.borrow().iter().map(JobReport::to_status).collect();
    // A step that was dropped has nothing to save, so it does not make the stop unclean.
    let clean = stopped.unfinished.is_empty() && stopped.finish_errors.is_empty();
    // What the runtime will take to end is part of the limit.
    let left = limits
        .total
        .saturating_sub(RUNTIME_GRACE)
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
    // The system waited for the service while the stop ran; it can stop waiting.
    drop(stops);
    Ended {
        exit,
        restart: restart_wanted,
    }
}

/// [`give_up`] for the updater of a run, off the threads that run async code. A fault of the disk takes
/// nothing back: the start is only not counted.
async fn give_up_unless_the_disk(of_the_disk: bool, updater: Option<&Arc<Updater>>) -> bool {
    let Some(updater) = updater else {
        return false;
    };
    let updater = Arc::clone(updater);
    offload(move || {
        if !of_the_disk {
            return give_up(&updater);
        }
        if let Err(error) = updater.uncount() {
            let error = Redactor::for_this_machine().text(&error.to_string());
            tracing::warn!(%error, "this start counts against the new version, because the state of the update cannot be saved");
        }
        false
    })
    .await
    .unwrap_or(false)
}

/// Records that the previous copy was put back, when it was and the history does not hold it yet.
async fn record_return(updater: &Arc<Updater>, store: &Blocking<Store>, clock: &Arc<dyn Clock>) {
    let asking = Arc::clone(updater);
    let Ok(Some((failed, restored))) = offload(move || asking.unreported_return()).await else {
        return;
    };
    let event = update::rolled_back_event(&failed, &restored, clock.now());
    let saved = store
        .run(move |store| -> Result<(), StoreError> {
            store.record_events(&[event], None)?;
            Ok(())
        })
        .await;
    if !matches!(saved, Ok(Ok(()))) {
        tracing::warn!("the return to the previous version could not be recorded");
        return;
    }
    let done = Arc::clone(updater);
    if !matches!(offload(move || done.return_reported()).await, Ok(Ok(()))) {
        tracing::warn!("the state of the update cannot be saved");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: a stuck service that restarts without end, or one that is not restarted for
    // hours because the clock was ahead at its last restart.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_stuck_service_restarts_once_an_hour_also_after_the_clock_was_set_back() {
        let root = tempfile::tempdir().expect("a folder");
        let paths = Paths::under(root.path());
        crate::paths::create_private_dir(paths.data_dir()).expect("the data folder");
        let at = |minutes| OffsetDateTime::UNIX_EPOCH + time::Duration::minutes(minutes);
        for (minutes, allowed) in [(600, true), (659, false), (661, true), (480, true)] {
            assert_eq!(
                restart_allowed(&paths, at(minutes)),
                allowed,
                "at {minutes}"
            );
        }
    }

    // Mistake caught: a start that put the previous version back and then meets a configuration it
    // cannot use ending without asking the system to start that version.
    #[test]
    fn a_start_that_already_went_back_still_asks_for_the_restart() {
        let beginning = Beginning {
            updater: None,
            start: Ok(Start::RolledBack {
                failed: "0.2.0".to_owned(),
                restored: "0.1.0".to_owned(),
            }),
        };
        assert!(beginning.give_up());
        assert!(!Beginning::none().give_up());
    }
}
