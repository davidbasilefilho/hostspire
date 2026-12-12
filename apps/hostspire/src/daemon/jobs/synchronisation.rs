//! Sharing the data with the other machines through the data repository.
//!
//! The job publishes what the store has pending to the branch of this machine. Being offline is
//! normal: nothing is lost and the next step pushes what was exported. A failure that only a person
//! can fix (a refused credential, a repository that is not a data repository, a newer format) is
//! remembered for an hour, so that it is reported without asking the remote again at every retry.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use super::{SYNCHRONISATION, minutes};
use crate::config::{Config, SyncSettings};
use crate::daemon::blocking::offload;
use crate::daemon::job::{BoxFuture, Context, Job, JobError, JobSpec};
use crate::daemon::source::StoreSource;
use crate::model::{Inventory, OffsetDateTime, Uuid};
use crate::paths::Paths;
use crate::store::{ExportOptions, Store, StoreError};
use crate::sync::{Cancel, Config as SyncConfig, Identity, Outcome, SyncError, Synchroniser};

/// The longest a step may take: a first publication of a long history is large.
const LIMIT: Duration = Duration::from_secs(600);

/// How long a failure that needs a person is remembered before the remote is asked again.
const REFUSED_FOR: Duration = Duration::from_secs(3600);

/// The most publications in one step. Each publishes a limited amount, so this bounds a step that
/// catches up after a long time offline; the next step goes on.
const MOST_ROUNDS: usize = 64;

/// Cancels the synchronisation when the step that started it is dropped, so that a step ended at
/// its time limit does not leave git running.
struct CancelOnDrop(Cancel);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// The job that publishes to the data repository.
pub(super) struct Synchronisation {
    spec: JobSpec,
    folder: PathBuf,
    identity_folder: PathBuf,
    database: PathBuf,
    settings: SyncSettings,
    inventory: watch::Receiver<Option<Arc<Inventory>>>,
    machine: Option<Uuid>,
    /// A failure that needs a person, and until when it is not tried again.
    refused: Option<(String, Instant)>,
}

impl Synchronisation {
    pub(super) fn new(
        paths: &Paths,
        config: &Config,
        inventory: watch::Receiver<Option<Arc<Inventory>>>,
    ) -> Synchronisation {
        Synchronisation {
            spec: JobSpec {
                name: SYNCHRONISATION,
                interval: minutes(config.sync.interval_minutes),
                limit: LIMIT,
                essential: false,
            },
            folder: paths.sync_dir(),
            identity_folder: paths.data_dir().to_path_buf(),
            database: paths.database(),
            settings: config.sync.clone(),
            inventory,
            machine: None,
            refused: None,
        }
    }

    /// The id of this machine in the data repository, made when the inventory is known.
    async fn resolve_machine(&self) -> Result<Uuid, JobError> {
        let mut inventory = self.inventory.clone();
        let fingerprint = {
            let seen = inventory
                .wait_for(Option::is_some)
                .await
                .map_err(|_| JobError::failed("synchronisation", "the inventory job stopped"))?;
            seen.as_deref().map(fingerprint_of).unwrap_or_default()
        };
        let folder = self.identity_folder.clone();
        let identity = offload(move || Identity::resolve(&folder, &fingerprint))
            .await?
            .map_err(|error| {
                JobError::failed("the identity of this machine cannot be read", error)
            })?;
        if identity.reissued {
            tracing::info!("this machine was recognised as a copy of another and has a new id");
        }
        Ok(identity.machine)
    }

    /// What a failure of synchronisation means for the job.
    fn fail(&mut self, error: SyncError) -> JobError {
        match error {
            SyncError::Source(source) => match source.downcast::<StoreError>() {
                Ok(store) => JobError::Storage(*store),
                Err(other) => {
                    JobError::failed("the store could not hand over the documents", other)
                }
            },
            other => {
                if !other.is_retryable() {
                    self.refused = Some((other.to_string(), Instant::now() + REFUSED_FOR));
                }
                JobError::failed("synchronisation failed", other)
            }
        }
    }
}

/// What tells this machine from another, without naming a person: the board and the processor.
fn fingerprint_of(inventory: &Inventory) -> String {
    format!(
        "{}|{}|{}",
        inventory.board.vendor.as_deref().unwrap_or_default(),
        inventory.board.model.as_deref().unwrap_or_default(),
        inventory.cpu.model,
    )
}

/// Publishes until nothing waits, or until the step has done its share.
fn publish_all(
    synchroniser: &Synchroniser,
    source: &mut StoreSource,
    machine: Uuid,
) -> Result<(), SyncError> {
    for _ in 0..MOST_ROUNDS {
        match synchroniser.publish(machine, source, OffsetDateTime::now_utc())? {
            Outcome::Synchronised { files, remaining } => {
                tracing::debug!(files, remaining, "published");
                if remaining == 0 {
                    return Ok(());
                }
            }
            Outcome::Offline => {
                tracing::debug!("the data repository cannot be reached; trying again later");
                return Ok(());
            }
        }
    }
    Ok(())
}

impl Job for Synchronisation {
    fn spec(&self) -> JobSpec {
        self.spec
    }

    fn step<'a>(&'a mut self, context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            if let Some((reason, until)) = &self.refused {
                if Instant::now() < *until {
                    return Err(JobError::failed(
                        "synchronisation needs your attention",
                        reason,
                    ));
                }
                self.refused = None;
            }
            let machine = match self.machine {
                Some(machine) => machine,
                None => {
                    let machine = self.resolve_machine().await?;
                    self.machine = Some(machine);
                    machine
                }
            };
            let synchroniser =
                Synchroniser::open(SyncConfig::new(&self.folder, &self.settings.remote))
                    .map_err(|error| self.fail(error))?;
            let _cancel = CancelOnDrop(synchroniser.cancel_token());
            let cancel = synchroniser.cancel_token();
            let database = self.database.clone();
            let name = if self.settings.machine_name.trim().is_empty() {
                let short: String = machine.simple().to_string().chars().take(8).collect();
                format!("machine-{short}")
            } else {
                self.settings.machine_name.trim().to_owned()
            };
            let options = ExportOptions {
                include_processes: self.settings.include_processes,
                include_projects: self.settings.include_projects,
            };
            let mut work = tokio::task::spawn_blocking(move || -> Result<(), SyncError> {
                let store =
                    Store::open(&database).map_err(|error| SyncError::Source(Box::new(error)))?;
                let mut source = StoreSource::new(store, name, options);
                publish_all(&synchroniser, &mut source, machine)
            });
            let joined = tokio::select! {
                joined = &mut work => joined,
                () = context.stop.cancelled() => {
                    cancel.cancel();
                    work.await
                }
            };
            let result = match joined {
                Ok(result) => result,
                Err(error) if error.is_panic() => {
                    return Err(JobError::Panicked {
                        message: crate::daemon::blocking::panic_message(
                            error.into_panic().as_ref(),
                        ),
                    });
                }
                Err(_) => {
                    return Err(JobError::failed("synchronisation", "the work was dropped"));
                }
            };
            match result {
                Ok(()) => Ok(()),
                Err(SyncError::Cancelled) if context.stop.is_cancelled() => Ok(()),
                Err(error) => Err(self.fail(error)),
            }
        })
    }
}
