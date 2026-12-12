//! The heartbeat and the state of the service and of every job.
//!
//! The heartbeat tells the next start how the previous run ended: a run whose last heartbeat is
//! the last sign of life and that did not mark a clean shutdown ended in a crash, a kill or a
//! power cut. The same step publishes the state of the service and the status of each job, which
//! `hostspire status` reads, and records that the machine woke from sleep, so that a gap in the
//! history is never mistaken for a crash.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::sync::watch;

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

/// The job that writes the heartbeat.
pub(super) struct Heartbeat {
    database: PathBuf,
    store: Blocking<Option<Store>>,
    reports: watch::Receiver<Vec<JobReport>>,
    wake: WakeDetector,
    /// Events of sleeps that the store does not have yet.
    unrecorded: Vec<Event>,
    /// The state of the service as the store has it.
    state: Option<Lifecycle>,
    /// The statuses of the jobs as the store has them.
    written: Vec<JobStatus>,
}

impl Heartbeat {
    pub(super) fn new(database: PathBuf, reports: watch::Receiver<Vec<JobReport>>) -> Heartbeat {
        Heartbeat {
            database,
            store: Blocking::new(None),
            reports,
            wake: WakeDetector::new(SLEEP),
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
            if let Some(gap) = self.wake.observe(now, Instant::now()) {
                tracing::info!(
                    seconds = gap.as_secs(),
                    "the machine slept or the service was suspended"
                );
                self.unrecorded.push(wake_event(now, gap));
            }
            let reports = self.reports.borrow().clone();
            let state = daemon_state(&reports);
            let statuses: Vec<JobStatus> = reports.iter().map(JobReport::to_status).collect();
            let changed: Vec<JobStatus> = statuses
                .iter()
                .filter(|status| !self.written.contains(status))
                .cloned()
                .collect();
            let write_state = self.state != Some(state);
            let events = self.unrecorded.clone();
            let database = self.database.clone();
            self.store
                .run(move |slot| -> Result<(), JobError> {
                    let store = ensure_store(slot, &database)?;
                    store.heartbeat(now)?;
                    if write_state {
                        store.set_state(state, now)?;
                    }
                    for status in &changed {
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
            self.written = statuses;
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
