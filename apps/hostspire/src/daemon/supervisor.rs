//! The one supervisor that runs every job.
//!
//! It owns the schedule, the time limits, the restarts and the status of the jobs, so that no job
//! starts a thread, sleeps, retries or stops in its own way:
//!
//! - each job runs in its own task, at its own interval; a step that takes longer than the
//!   interval makes the starts it missed collapse into one that follows at once, instead of piling
//!   up, which is also what happens after the machine sleeps;
//! - a step that fails, panics or exceeds its time limit is logged, counted and tried again after
//!   a delay that grows from 1 s to 5 min and starts over after a step that works;
//! - a job never affects another: failing, panicking or hanging stays inside its own task;
//! - only a storage failure that cannot be recovered ends the service, which the supervisor
//!   reports through [`Supervisor::fatal`] and leaves to the life cycle;
//! - stopping cancels every job, lets each finish within a time budget and reports the ones that
//!   did not.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use time::OffsetDateTime;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use super::blocking::panic_message;
use super::job::{BoxFuture, Clock, Context, Job, JobError};
use crate::store::{JobStatus, Lifecycle};

/// The longest delay before a failed step is tried again.
const LONGEST_RETRY: Duration = Duration::from_secs(300);

/// The shortest interval a job can have; a zero interval would make a timer fail.
const SHORTEST_INTERVAL: Duration = Duration::from_millis(1);

/// Removes what must not be logged or stored from the text of an error.
pub type Sanitizer = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// What the supervisor knows about one job: the status that is stored, logged and shown.
#[derive(Debug, Clone, PartialEq)]
pub struct JobReport {
    /// The name of the job.
    pub name: &'static str,
    /// Whether the service waits for the job to work once before it is `running`.
    pub essential: bool,
    /// What the job is doing.
    pub state: Lifecycle,
    /// When it entered this state.
    pub since: OffsetDateTime,
    /// When a step last worked, if one ever did.
    pub last_success: Option<OffsetDateTime>,
    /// How many steps have failed since the service started.
    pub failures: u64,
    /// How many steps in a row have failed, which sets the delay before the next.
    pub consecutive_failures: u32,
    /// What went wrong the last time, without paths or names.
    pub last_error: Option<String>,
}

impl JobReport {
    fn new(name: &'static str, essential: bool, at: OffsetDateTime) -> JobReport {
        JobReport {
            name,
            essential,
            state: Lifecycle::Starting,
            since: at,
            last_success: None,
            failures: 0,
            consecutive_failures: 0,
            last_error: None,
        }
    }

    /// What is stored for the job.
    #[must_use]
    pub fn to_status(&self) -> JobStatus {
        JobStatus {
            name: self.name.to_owned(),
            state: self.state,
            since: self.since,
            last_success: self.last_success,
            failures: self.failures,
            last_error: self.last_error.clone(),
        }
    }

    fn enter(&mut self, state: Lifecycle, at: OffsetDateTime) {
        if self.state != state {
            self.state = state;
            self.since = at;
        }
    }

    fn working(&self) -> bool {
        !matches!(self.state, Lifecycle::Stopping | Lifecycle::Stopped)
    }

    fn succeeded(&mut self, at: OffsetDateTime) {
        self.last_success = Some(at);
        self.consecutive_failures = 0;
        if self.working() {
            self.enter(Lifecycle::Running, at);
        }
    }

    fn failed(&mut self, at: OffsetDateTime, error: String) {
        self.failures += 1;
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.last_error = Some(error);
        if self.working() {
            self.enter(Lifecycle::Degraded, at);
        }
    }
}

/// The state of the service as a whole, from the state of its jobs: `degraded` while some job is
/// failing, `starting` until every essential job has worked once, and `running` after that. The
/// phases of stopping belong to the life cycle, not to the jobs.
#[must_use]
pub fn daemon_state(reports: &[JobReport]) -> Lifecycle {
    if reports
        .iter()
        .any(|report| report.state == Lifecycle::Degraded)
    {
        Lifecycle::Degraded
    } else if reports
        .iter()
        .any(|report| report.essential && report.last_success.is_none())
    {
        Lifecycle::Starting
    } else {
        Lifecycle::Running
    }
}

/// How long to wait before trying again after `consecutive_failures` steps in a row have failed:
/// 1 s, 2 s, 4 s and so on up to 5 min.
#[must_use]
pub fn retry_delay(consecutive_failures: u32) -> Duration {
    let doublings = consecutive_failures.saturating_sub(1).min(16);
    Duration::from_secs(1_u64 << doublings).min(LONGEST_RETRY)
}

/// Why the service cannot go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fatal {
    /// The job whose step found it.
    pub job: &'static str,
    /// What went wrong, without paths or names.
    pub error: String,
}

/// How stopping went.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StopReport {
    /// The jobs that did not finish within the budget and were ended.
    pub unfinished: Vec<&'static str>,
    /// The jobs whose finishing failed, with why: what they held may not be saved.
    pub finish_errors: Vec<(&'static str, String)>,
}

/// What a supervisor needs besides the jobs.
pub struct SupervisorConfig {
    /// The time of day.
    pub clock: Arc<dyn Clock>,
    /// Cleans the text of errors before they are logged or stored.
    pub sanitize: Sanitizer,
    /// Where the supervisor publishes the report of every job after each change.
    pub reports: watch::Sender<Vec<JobReport>>,
}

/// What the tasks share.
struct Shared {
    clock: Arc<dyn Clock>,
    sanitize: Sanitizer,
    reports: watch::Sender<Vec<JobReport>>,
    fatal: watch::Sender<Option<Fatal>>,
}

impl Shared {
    fn update(&self, name: &'static str, change: impl FnOnce(&mut JobReport)) {
        self.reports.send_modify(|reports| {
            if let Some(report) = reports.iter_mut().find(|report| report.name == name) {
                change(report);
            }
        });
    }
}

/// How a task of the supervisor ended.
struct TaskEnd {
    name: &'static str,
    finish_error: Option<String>,
}

/// Runs the jobs, each in its own task.
pub struct Supervisor {
    stop: CancellationToken,
    tasks: JoinSet<TaskEnd>,
    shared: Arc<Shared>,
    fatal: watch::Receiver<Option<Fatal>>,
    names: Vec<&'static str>,
}

impl Supervisor {
    /// Starts every job at once; the first step of each runs immediately.
    ///
    /// It must be called inside a Tokio runtime.
    #[must_use]
    pub fn start(jobs: Vec<Box<dyn Job>>, config: SupervisorConfig) -> Supervisor {
        let now = config.clock.now();
        let specs: Vec<_> = jobs.iter().map(|job| job.spec()).collect();
        let _ = config.reports.send_replace(
            specs
                .iter()
                .map(|spec| JobReport::new(spec.name, spec.essential, now))
                .collect(),
        );
        let (fatal_sender, fatal) = watch::channel(None);
        let shared = Arc::new(Shared {
            clock: config.clock,
            sanitize: config.sanitize,
            reports: config.reports,
            fatal: fatal_sender,
        });
        let stop = CancellationToken::new();
        let context = Context {
            stop: stop.clone(),
            clock: Arc::clone(&shared.clock),
        };
        let mut tasks = JoinSet::new();
        for job in jobs {
            tasks.spawn(run_job(job, context.clone(), Arc::clone(&shared)));
        }
        Supervisor {
            stop,
            tasks,
            shared,
            fatal,
            names: specs.iter().map(|spec| spec.name).collect(),
        }
    }

    /// Resolves when a job meets a storage failure that cannot be recovered. It never resolves
    /// otherwise, so it belongs in a `select!` with the other reasons to stop.
    pub async fn fatal(&self) -> Fatal {
        let mut receiver = self.fatal.clone();
        let found = match receiver.wait_for(Option::is_some).await {
            Ok(seen) => (*seen).clone(),
            Err(_) => None,
        };
        match found {
            Some(fatal) => fatal,
            None => std::future::pending().await,
        }
    }

    /// Cancels every job and waits for each to finish, for at most `budget`. What is still running
    /// then is ended and named in the report.
    pub async fn stop(mut self, budget: Duration) -> StopReport {
        self.stop.cancel();
        let now = self.shared.clock.now();
        self.shared.reports.send_modify(|reports| {
            for report in reports.iter_mut().filter(|report| report.working()) {
                report.enter(Lifecycle::Stopping, now);
            }
        });
        let deadline = Instant::now() + budget;
        let mut finished: Vec<&'static str> = Vec::new();
        let mut finish_errors = Vec::new();
        while let Ok(Some(joined)) = tokio::time::timeout_at(deadline, self.tasks.join_next()).await
        {
            match joined {
                Ok(end) => {
                    finished.push(end.name);
                    if let Some(error) = end.finish_error {
                        finish_errors.push((end.name, error));
                    }
                }
                Err(error) => {
                    tracing::error!(%error, "a job task ended without reporting");
                }
            }
        }
        // Dropping the set ends the tasks that are left.
        let unfinished = self
            .names
            .iter()
            .copied()
            .filter(|name| !finished.contains(name))
            .collect();
        StopReport {
            unfinished,
            finish_errors,
        }
    }
}

/// Polls a future and turns a panic in it into an error, so that a job that panics is one that
/// failed.
struct Guarded<'a> {
    inner: BoxFuture<'a, Result<(), JobError>>,
}

impl Future for Guarded<'_> {
    type Output = Result<(), JobError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let inner = &mut self.inner;
        match catch_unwind(AssertUnwindSafe(|| inner.as_mut().poll(cx))) {
            Ok(poll) => poll,
            Err(payload) => Poll::Ready(Err(JobError::Panicked {
                message: panic_message(payload.as_ref()),
            })),
        }
    }
}

/// Runs `work` for at most `limit`, with a panic counted as a failure.
async fn guarded(
    work: BoxFuture<'_, Result<(), JobError>>,
    limit: Duration,
) -> Result<(), JobError> {
    match tokio::time::timeout(limit, Guarded { inner: work }).await {
        Ok(result) => result,
        Err(_) => Err(JobError::TimedOut {
            seconds: limit.as_secs(),
        }),
    }
}

/// The life of one job: step at its interval, retry with a growing delay after a failure, then
/// finish when the service stops.
async fn run_job(mut job: Box<dyn Job>, context: Context, shared: Arc<Shared>) -> TaskEnd {
    let spec = job.spec();
    let name = spec.name;
    let mut ticker = tokio::time::interval(spec.interval.max(SHORTEST_INTERVAL));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut consecutive: u32 = 0;
    loop {
        let go = if consecutive == 0 {
            tokio::select! {
                biased;
                () = context.stop.cancelled() => false,
                _ = ticker.tick() => true,
            }
        } else {
            tokio::select! {
                biased;
                () = context.stop.cancelled() => false,
                () = tokio::time::sleep(retry_delay(consecutive)) => true,
            }
        };
        if !go {
            break;
        }
        let step: BoxFuture<'_, Result<(), JobError>> = {
            let job = &mut *job;
            let context = &context;
            Box::pin(async move { job.step(context).await })
        };
        match guarded(step, spec.limit).await {
            Ok(()) => {
                if consecutive > 0 {
                    // After a retry the interval starts over, instead of firing at once.
                    ticker.reset();
                }
                consecutive = 0;
                let now = shared.clock.now();
                shared.update(name, |report| report.succeeded(now));
            }
            Err(error) => {
                consecutive = consecutive.saturating_add(1);
                let text = (shared.sanitize)(&error.to_string());
                tracing::warn!(
                    job = name,
                    failures = consecutive,
                    retry_in_seconds = retry_delay(consecutive).as_secs(),
                    error = %text,
                    "a job step failed",
                );
                let now = shared.clock.now();
                shared.update(name, |report| report.failed(now, text.clone()));
                if error.is_fatal() {
                    let _ = shared.fatal.send_replace(Some(Fatal {
                        job: name,
                        error: text,
                    }));
                    break;
                }
            }
        }
    }
    let finish: BoxFuture<'_, Result<(), JobError>> = {
        let job = &mut *job;
        let context = &context;
        Box::pin(async move { job.finish(context).await })
    };
    let finish_error = match guarded(finish, spec.limit).await {
        Ok(()) => None,
        Err(error) => {
            let text = (shared.sanitize)(&error.to_string());
            tracing::warn!(job = name, error = %text, "a job could not finish what it held");
            Some(text)
        }
    };
    let now = shared.clock.now();
    shared.update(name, |report| report.enter(Lifecycle::Stopped, now));
    TaskEnd { name, finish_error }
}
