//! Reading the machine every few seconds, and following the programs that run on it.
//!
//! One step is one tick of the collector: the readings of the machine, the biggest users of
//! resources, and the sessions that opened, went on or closed. What a step takes from the
//! collector is kept in the job until the store has it, so that a step that fails, or is ended at
//! its time limit, loses nothing: the next step stores what was left first. What the other jobs
//! hand over (the events of the logs, the inventory) is taken from its channel only once the store
//! is open, so that a step that cannot open it leaves it where it is.
//!
//! A session that goes on is stored every minute without its series, and every five minutes with it.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use time::OffsetDateTime;
use tokio::sync::{mpsc, watch};

use super::{Handover, SAMPLING, STABILITY_CURSOR};
use crate::collect::{self, Collector, CollectorConfig};
use crate::config::Config;
use crate::daemon::blocking::Confined;
use crate::daemon::convert::session_record;
use crate::daemon::frame_rate::frame_rate_helper;
use crate::daemon::job::{BoxFuture, Context, Job, JobError, JobSpec};
use crate::model::{
    ActivityKind, Inventory, Metric, ProcessUsage, Reading, Sample, SessionOutcome, Uuid,
};
use crate::store::{SessionRecord, Store};

/// The most readings kept while the store does not take them: ten minutes at the default interval.
/// Beyond it the oldest are dropped, so that a broken database cannot grow the memory of the service.
const MOST_PENDING_SAMPLES: usize = 300;

/// How often the open sessions are stored again, so that a crash loses at most this much of them.
const PROGRESS: time::Duration = time::Duration::seconds(60);

/// How often that is done with the series of the sessions, so that a crash loses at most this much of
/// them. The series is written whole, at a cost that grows with the session, so it is done less often.
const SERIES_PROGRESS: time::Duration = time::Duration::minutes(5);

/// The longest a step may take.
const LIMIT: Duration = Duration::from_secs(30);

/// What the job keeps between steps, on the blocking pool.
struct State {
    store: Store,
    collector: Collector,
    samples: VecDeque<Sample>,
    sessions: BTreeMap<Uuid, SessionRecord>,
    handovers: VecDeque<Handover>,
    kinds: HashMap<Uuid, ActivityKind>,
    progress: Option<OffsetDateTime>,
    series_progress: Option<OffsetDateTime>,
}

impl State {
    fn open(database: &Path, config: CollectorConfig) -> Result<State, JobError> {
        Ok(State {
            store: Store::open(database)?,
            collector: Collector::new(config),
            samples: VecDeque::new(),
            sessions: BTreeMap::new(),
            handovers: VecDeque::new(),
            kinds: HashMap::new(),
            progress: None,
            series_progress: None,
        })
    }

    /// Keeps the records for the store, and notes which kinds of programs are running. A record
    /// without a series leaves the series that the store has of that session as it is.
    fn stage(&mut self, records: &[collect::SessionRecord]) {
        for record in records {
            if record.outcome == SessionOutcome::Open {
                self.kinds.insert(record.id, record.program.activity.kind);
            } else {
                self.kinds.remove(&record.id);
            }
            self.sessions.insert(record.id, session_record(record));
        }
    }

    /// One tick. Returns whether a game or a build is running.
    fn tick(
        &mut self,
        now: OffsetDateTime,
        incoming: Vec<Handover>,
        inventory: Option<Arc<Inventory>>,
    ) -> Result<bool, JobError> {
        for mut handover in incoming {
            let amended = self.collector.note_events(&mut handover.events);
            self.stage(&amended);
            self.handovers.push_back(handover);
        }
        if let Some(inventory) = inventory {
            self.collector.use_inventory(&inventory);
        }
        let collected = self.collector.tick(now);
        let mut sample = collected.sample;
        for usage in &collected.usage {
            push_usage(&mut sample.readings, usage);
        }
        self.samples.push_back(sample);
        while self.samples.len() > MOST_PENDING_SAMPLES {
            self.samples.pop_front();
        }
        self.stage(&collected.sessions.opened);
        self.stage(&collected.sessions.closed);
        if self.progress.is_none_or(|last| now - last >= PROGRESS) {
            let with_series = self
                .series_progress
                .is_none_or(|last| now - last >= SERIES_PROGRESS);
            let open = if with_series {
                self.series_progress = Some(now);
                self.collector.open_sessions()
            } else {
                self.collector.open_progress()
            };
            self.stage(&open);
            self.progress = Some(now);
        }
        let busy = self
            .kinds
            .values()
            .any(|kind| matches!(kind, ActivityKind::Game | ActivityKind::Build));
        self.flush()?;
        Ok(busy)
    }

    /// Gives the store everything that is waiting for it, oldest first, and forgets what it took.
    fn flush(&mut self) -> Result<(), JobError> {
        if !self.samples.is_empty() {
            let batch: Vec<Sample> = self.samples.iter().cloned().collect();
            self.store.record_samples(&batch)?;
            self.samples.clear();
        }
        while let Some(handover) = self.handovers.front() {
            let position = Some((STABILITY_CURSOR, handover.cursor.as_str()));
            self.store.record_events(&handover.events, position)?;
            self.handovers.pop_front();
        }
        let waiting: Vec<Uuid> = self.sessions.keys().copied().collect();
        for id in waiting {
            if let Some(record) = self.sessions.get(&id) {
                self.store.record_session(record)?;
            }
            self.sessions.remove(&id);
        }
        Ok(())
    }

    /// Ends the open sessions as interrupted, because the service stops, and stores them.
    fn finish(&mut self, now: OffsetDateTime) -> Result<(), JobError> {
        let closed = self.collector.interrupt(now);
        self.stage(&closed);
        self.flush()
    }
}

/// The readings that say what one executable uses, for the sessions of programs and for the
/// biggest users outside them.
fn push_usage(readings: &mut Vec<Reading>, usage: &ProcessUsage) {
    let label = || Some(usage.executable.clone());
    readings.extend(Reading::new(Metric::ProcessCpu, label(), usage.cpu_percent));
    readings.extend(Reading::new(
        Metric::ProcessMem,
        label(),
        usage.memory_bytes as f64,
    ));
    if let Some(gpu) = usage.gpu_percent {
        readings.extend(Reading::new(Metric::ProcessGpu, label(), gpu));
    }
}

/// What the thread of the job holds: the state once the store is open, and what the other jobs
/// hand over, which is only taken once there is a state to give it to.
struct Intake {
    database: PathBuf,
    collector: CollectorConfig,
    state: Option<State>,
    handovers: mpsc::Receiver<Handover>,
    inventory: watch::Receiver<Option<Arc<Inventory>>>,
}

impl Intake {
    /// One step: opens the state if it is not, takes what was handed over and ticks.
    fn step(&mut self, now: OffsetDateTime) -> Result<bool, JobError> {
        if self.state.is_none() {
            // The configuration is copied only for an attempt to open, not for every tick.
            self.state = Some(State::open(&self.database, self.collector.clone())?);
        }
        let Some(state) = self.state.as_mut() else {
            return Err(JobError::failed("sampling", "the state was not opened"));
        };
        let mut incoming = Vec::new();
        while let Ok(handover) = self.handovers.try_recv() {
            incoming.push(handover);
        }
        let inventory = if self.inventory.has_changed().unwrap_or(false) {
            self.inventory.borrow_and_update().clone()
        } else {
            None
        };
        state.tick(now, incoming, inventory)
    }
}

/// The job that reads the machine and follows the programs on it.
pub(super) struct Sampling {
    spec: JobSpec,
    intake: Confined<Intake>,
    busy: watch::Sender<bool>,
}

impl Sampling {
    pub(super) fn new(
        database: PathBuf,
        config: &Config,
        handovers: mpsc::Receiver<Handover>,
        inventory: watch::Receiver<Option<Arc<Inventory>>>,
        busy: watch::Sender<bool>,
    ) -> Sampling {
        let mut collector = config.collector_config();
        // The frame rate is read by a copy of this program, which the sampler starts and replaces
        // while a game is in the foreground.
        collector.sampler.fps_helper = frame_rate_helper();
        Sampling {
            spec: JobSpec {
                name: SAMPLING,
                interval: Duration::from_secs(u64::from(config.sampling.interval_seconds)),
                limit: LIMIT,
                essential: true,
            },
            intake: Confined::new(SAMPLING, move || Intake {
                database,
                collector,
                state: None,
                handovers,
                inventory,
            }),
            busy,
        }
    }
}

impl Job for Sampling {
    fn spec(&self) -> JobSpec {
        self.spec
    }

    fn step<'a>(&'a mut self, context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let now = context.clock.now();
            let busy = self.intake.run(move |intake| intake.step(now)).await??;
            let _ = self.busy.send_replace(busy);
            Ok(())
        })
    }

    fn finish<'a>(&'a mut self, context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let now = context.clock.now();
            self.intake
                // Taking the state also closes its store before the service goes on stopping.
                .run(move |intake| match intake.state.take() {
                    Some(mut state) => state.finish(now),
                    None => Ok(()),
                })
                .await?
        })
    }
}
