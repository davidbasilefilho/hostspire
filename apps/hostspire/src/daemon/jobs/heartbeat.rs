//! The heartbeat and the state of the service and of every job.
//!
//! The heartbeat tells the next start how the previous run ended: a run whose last heartbeat is
//! the last sign of life and that did not mark a clean shutdown ended in a crash, a kill or a
//! power cut. The same step publishes the state of the service and the status of each job, which
//! `hostspire status` reads.
//!
//! The machine's sleeps are noticed apart from the step, by a task that beats at its own steady
//! pace: a step that fails is tried again after a delay that grows, and a gap between such tries
//! is no sleep. The task only keeps the events of the sleeps, which the step stores with the
//! heartbeat, so that a gap in the history is never mistaken for a crash.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use time::OffsetDateTime;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use super::{HEARTBEAT, ensure_store};
use crate::daemon::blocking::Blocking;
use crate::daemon::job::{BoxFuture, Context, Job, JobError, JobSpec};
use crate::daemon::supervisor::{JobReport, daemon_state};
use crate::daemon::wake::{WakeDetector, wake_event};
use crate::model::Event;
use crate::store::{JobStatus, Lifecycle, Store};

/// How often the service says it is alive. It is also how finely a crash is dated.
const INTERVAL: Duration = Duration::from_secs(5);

/// The longest a step may take.
const LIMIT: Duration = Duration::from_secs(30);

/// A pause between two beats that is taken for a sleep: six beats.
const SLEEP: Duration = Duration::from_secs(30);

/// How old the stored time of a job's last success may be before it is written again. A job that
/// works says so at every step, which is far more often than anyone reads it.
const STALE: time::Duration = time::Duration::seconds(60);

/// Whether the store must be given `status`, knowing what it was last given for the job.
fn must_write(written: &[JobStatus], status: &JobStatus) -> bool {
    let Some(before) = written.iter().find(|before| before.name == status.name) else {
        return true;
    };
    let worked_again = match (before.last_success, status.last_success) {
        (None, Some(_)) => true,
        (Some(then), Some(now)) => (now - then).abs() >= STALE,
        (_, None) => false,
    };
    before.state != status.state
        || before.since != status.since
        || before.failures != status.failures
        || before.last_error != status.last_error
        || worked_again
}

/// The task that notices sleeps, with the events of the ones that were not stored yet.
struct Sleeps {
    events: Arc<Mutex<Vec<Event>>>,
    task: JoinHandle<()>,
}

impl Sleeps {
    /// Starts the task, which beats from now until this is dropped. It must be called inside a
    /// Tokio runtime.
    fn start() -> Sleeps {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let task = tokio::spawn(async move {
            let mut detector = WakeDetector::new(SLEEP);
            let mut beats = tokio::time::interval(INTERVAL);
            beats.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                beats.tick().await;
                let now = OffsetDateTime::now_utc();
                if let Some(gap) = detector.observe(now, Instant::now()) {
                    tracing::info!(
                        seconds = gap.as_secs(),
                        "the machine slept or the service was suspended"
                    );
                    sink.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(wake_event(now, gap));
                }
            }
        });
        Sleeps { events, task }
    }

    /// The events of the sleeps that were noticed since the last call.
    fn take(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Drop for Sleeps {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The job that writes the heartbeat.
pub(super) struct Heartbeat {
    database: PathBuf,
    store: Blocking<Option<Store>>,
    reports: watch::Receiver<Vec<JobReport>>,
    sleeps: Sleeps,
    /// Events of sleeps that the store does not have yet.
    unrecorded: Vec<Event>,
    /// The state of the service as the store has it.
    state: Option<Lifecycle>,
    /// The statuses of the jobs as the store has them.
    written: Vec<JobStatus>,
}

impl Heartbeat {
    /// The job. It must be built inside a Tokio runtime, which its task of sleeps needs.
    pub(super) fn new(database: PathBuf, reports: watch::Receiver<Vec<JobReport>>) -> Heartbeat {
        Heartbeat {
            database,
            store: Blocking::new(None),
            reports,
            sleeps: Sleeps::start(),
            unrecorded: Vec::new(),
            state: None,
            written: Vec::new(),
        }
    }
}

impl Job for Heartbeat {
    fn spec(&self) -> JobSpec {
        JobSpec {
            name: HEARTBEAT,
            interval: INTERVAL,
            limit: LIMIT,
            essential: true,
        }
    }

    fn step<'a>(&'a mut self, context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let now = context.clock.now();
            self.unrecorded.extend(self.sleeps.take());
            let reports = self.reports.borrow().clone();
            let state = daemon_state(&reports);
            let changed: Vec<JobStatus> = reports
                .iter()
                .map(JobReport::to_status)
                .filter(|status| must_write(&self.written, status))
                .collect();
            let write_state = self.state != Some(state);
            let events = self.unrecorded.clone();
            let database = self.database.clone();
            let to_write = changed.clone();
            self.store
                .run(move |slot| -> Result<(), JobError> {
                    let store = ensure_store(slot, &database)?;
                    store.heartbeat(now)?;
                    if write_state {
                        store.set_state(state, now)?;
                    }
                    for status in &to_write {
                        store.set_job(status)?;
                    }
                    if !events.is_empty() {
                        store.record_events(&events, None)?;
                    }
                    Ok(())
                })
                .await??;
            self.unrecorded.clear();
            self.state = Some(state);
            for status in changed {
                match self.written.iter_mut().find(|row| row.name == status.name) {
                    Some(row) => *row = status,
                    None => self.written.push(status),
                }
            }
            Ok(())
        })
    }

    fn finish<'a>(&'a mut self, context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let now = context.clock.now();
            let database = self.database.clone();
            self.store
                .run(move |slot| -> Result<(), JobError> {
                    ensure_store(slot, &database)?.set_state(Lifecycle::Stopping, now)?;
                    Ok(())
                })
                .await?
        })
    }
}
