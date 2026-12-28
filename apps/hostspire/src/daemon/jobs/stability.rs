//! Reading the system logs for crashes, hardware errors and resets.
//!
//! The job reads from the position it stored last time and hands what it found, with the new
//! position, to the sampling job, which ties the events to the sessions they ended and stores both
//! together. The position moves in the job only after the hand-over succeeded, so an event read
//! is never skipped; reading it again, which the overlap of the reader does anyway, is harmless
//! because events are stored once by their key.

use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::mpsc;

use super::{Handover, STABILITY, STABILITY_CURSOR, minutes};
use crate::collect::{Cursor, Redactor, StabilityConfig, StabilityReader};
use crate::config::Config;
use crate::daemon::blocking::offload;
use crate::daemon::job::{BoxFuture, Context, Job, JobError, JobSpec};
use crate::store::Store;

/// The longest a reading of the logs may take.
const LIMIT: Duration = Duration::from_secs(120);

/// The job that reads the system logs.
pub(super) struct Stability {
    spec: JobSpec,
    database: PathBuf,
    reader: StabilityReader,
    cursor: Option<Cursor>,
    handovers: mpsc::Sender<Handover>,
}

impl Stability {
    pub(super) fn new(
        database: PathBuf,
        config: &Config,
        redactor: Redactor,
        handovers: mpsc::Sender<Handover>,
    ) -> Stability {
        Stability {
            spec: JobSpec {
                name: STABILITY,
                interval: minutes(config.stability.interval_minutes),
                limit: LIMIT,
                essential: false,
            },
            database,
            reader: StabilityReader::new(redactor, StabilityConfig::default()),
            cursor: None,
            handovers,
        }
    }

    /// Where reading stopped last time: the stored position, or the start when there is none or it
    /// cannot be read, which repeats events and loses none.
    async fn stored_cursor(&self) -> Result<Cursor, JobError> {
        let database = self.database.clone();
        offload(move || -> Result<Cursor, JobError> {
            let store = Store::open_read_only(&database)?;
            Ok(match store.cursor(STABILITY_CURSOR)? {
                Some(text) => Cursor::from_json(&text).unwrap_or_else(|_| {
                    tracing::warn!(
                        "the stored position in the system logs was damaged; reading from the start"
                    );
                    Cursor::new()
                }),
                None => Cursor::new(),
            })
        })
        .await?
    }
}

impl Job for Stability {
    fn spec(&self) -> JobSpec {
        self.spec
    }

    fn step<'a>(&'a mut self, context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cursor = match &self.cursor {
                Some(cursor) => cursor.clone(),
                None => {
                    let stored = self.stored_cursor().await?;
                    self.cursor = Some(stored.clone());
                    stored
                }
            };
            let now = context.clock.now();
            let reader = self.reader.clone();
            let read = offload(move || reader.read(&cursor, now)).await?;
            for (source, reason) in read.report.problems() {
                tracing::debug!(
                    source,
                    reason,
                    "a source of stability events is not available"
                );
            }
            let json = read.cursor.to_json().map_err(|error| {
                JobError::failed("the position in the logs cannot be saved", error)
            })?;
            let found = read.events.len();
            self.handovers
                .send(Handover {
                    events: read.events,
                    cursor: json,
                })
                .await
                .map_err(|_| {
                    JobError::failed(
                        "the events cannot be handed over",
                        "the sampling job is not receiving",
                    )
                })?;
            self.cursor = Some(read.cursor);
            tracing::debug!(events = found, "read the system logs");
            Ok(())
        })
    }
}
