//! Fake jobs and a clock that follows paused time, so that minutes of the service run in an instant.
//!
//! Nothing here touches the machine: a fake job only sleeps on the paused clock, which keeps the
//! tests exact. Real blocking work would let the runtime move the paused clock forward early.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hostspire::daemon::{
    BoxFuture, Clock, Context, Job, JobError, JobReport, JobSpec, Supervisor, SupervisorConfig,
};
use hostspire::store::StoreError;
use time::OffsetDateTime;
use tokio::sync::watch;
use tokio::time::Instant;

/// The time of day as paused time tells it: the epoch plus what has passed since the test began.
pub struct VirtualClock {
    origin: Instant,
}

impl Clock for VirtualClock {
    fn now(&self) -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH + self.origin.elapsed()
    }
}

/// What one step of a fake job does, in the order of the steps it is asked to make.
#[derive(Debug, Clone, Copy)]
pub enum Step {
    /// Works at once.
    Work,
    /// Works after this many seconds.
    Take(u64),
    /// Fails with an error that a retry may fix.
    Fail,
    /// Panics.
    Panic,
    /// Never ends, so that only the time limit or the end of the service stops it.
    Hang,
    /// Fails because another process holds the database for a moment.
    Busy,
    /// Fails because one stored value cannot be read, which stays with that row.
    BadRow,
    /// Fails because the file is not a database, which nothing can cure while it stays.
    NotADatabase,
    /// Fails because a newer version wrote the database.
    NewerDatabase,
}

/// What a test sees of a fake job after it ran.
#[derive(Clone)]
pub struct Log {
    started: Arc<Mutex<Vec<u64>>>,
    finished: Arc<AtomicBool>,
}

impl Log {
    /// The second, from the start of the test, at which each step began.
    pub fn started(&self) -> Vec<u64> {
        self.started.lock().unwrap().clone()
    }

    /// Whether the job was asked to finish, which is how it saves what it holds.
    pub fn finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }
}

struct Fake {
    spec: JobSpec,
    origin: Instant,
    script: Vec<Step>,
    log: Log,
}

/// Whole seconds, rounded, because paused time moves in whole milliseconds.
fn seconds(elapsed: Duration) -> u64 {
    elapsed.as_secs_f64().round() as u64
}

impl Job for Fake {
    fn spec(&self) -> JobSpec {
        self.spec
    }

    fn step<'a>(&'a mut self, _context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let index = {
                let mut started = self.log.started.lock().unwrap();
                started.push(seconds(self.origin.elapsed()));
                started.len() - 1
            };
            match self.script.get(index).copied().unwrap_or(Step::Work) {
                Step::Work => Ok(()),
                Step::Take(wait) => {
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    Ok(())
                }
                Step::Fail => Err(JobError::failed("the fake job failed", "on purpose")),
                Step::Panic => panic!("the fake job panicked on purpose"),
                Step::Hang => std::future::pending().await,
                Step::Busy => Err(JobError::Storage(StoreError::Busy(Box::new(
                    std::io::Error::other("held by another process"),
                )))),
                Step::BadRow => Err(JobError::Storage(StoreError::Corrupt(
                    "on purpose".to_owned(),
                ))),
                Step::NotADatabase => Err(JobError::Storage(StoreError::from(
                    rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_NOTADB),
                        None,
                    ),
                ))),
                Step::NewerDatabase => Err(JobError::Storage(StoreError::NewerSchema {
                    found: 99,
                    supported: 1,
                })),
            }
        })
    }

    fn finish<'a>(&'a mut self, _context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            self.log.finished.store(true, Ordering::SeqCst);
            Ok(())
        })
    }
}

/// A fake job that steps every `interval` seconds and does what `script` says, then works.
pub struct Fakes {
    origin: Instant,
    jobs: Vec<Box<dyn Job>>,
}

impl Fakes {
    /// Starts counting seconds from now.
    pub fn begin() -> Fakes {
        Fakes {
            origin: Instant::now(),
            jobs: Vec::new(),
        }
    }

    /// Adds a job and returns what the test can see of it. A step may take an hour.
    pub fn job(
        &mut self,
        name: &'static str,
        interval: u64,
        essential: bool,
        script: &[Step],
    ) -> Log {
        self.limited(name, interval, 3600, essential, script)
    }

    /// Adds a job whose steps may take `limit` seconds, and returns what the test can see of it.
    pub fn limited(
        &mut self,
        name: &'static str,
        interval: u64,
        limit: u64,
        essential: bool,
        script: &[Step],
    ) -> Log {
        let log = Log {
            started: Arc::new(Mutex::new(Vec::new())),
            finished: Arc::new(AtomicBool::new(false)),
        };
        self.jobs.push(Box::new(Fake {
            spec: JobSpec {
                name,
                interval: Duration::from_secs(interval),
                limit: Duration::from_secs(limit),
                essential,
            },
            origin: self.origin,
            script: script.to_vec(),
            log: log.clone(),
        }));
        log
    }

    /// The jobs added so far, for a life cycle that runs them itself.
    pub fn into_jobs(self) -> Vec<Box<dyn Job>> {
        self.jobs
    }

    /// Starts the supervisor with the jobs added so far.
    pub fn start(self) -> Running {
        let (reports_sender, reports) = watch::channel(Vec::new());
        let supervisor = Supervisor::start(
            self.jobs,
            SupervisorConfig {
                clock: Arc::new(VirtualClock {
                    origin: self.origin,
                }),
                sanitize: Arc::new(|text: &str| text.to_owned()),
                reports: reports_sender,
            },
        );
        Running {
            supervisor,
            reports,
        }
    }
}

/// A supervisor that runs fake jobs.
pub struct Running {
    pub supervisor: Supervisor,
    pub reports: watch::Receiver<Vec<JobReport>>,
}

impl Running {
    /// The report of the job with this name.
    pub fn report(&self, name: &str) -> JobReport {
        self.reports
            .borrow()
            .iter()
            .find(|report| report.name == name)
            .cloned()
            .unwrap()
    }
}

/// Lets `seconds` of paused time pass.
pub async fn pass(seconds: u64) {
    tokio::time::sleep(Duration::from_secs(seconds)).await;
}
