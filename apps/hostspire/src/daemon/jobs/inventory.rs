//! Reading the hardware and software of the machine.
//!
//! The inventory is stored only when it changed, and a change produces an event with the old and
//! the new value, so that a shift in performance can be tied to its cause. What a read found waits
//! in the job, with its events, until the store has both: a step that fails is tried again from the
//! store, without reading the machine again.
//!
//! The store takes the events and the inventory in two writes, so the events go first. A crash
//! between them stores the events, and the next read finds the inventory still unchanged and
//! derives them again at its own time, so a change can be told twice but never not at all.
//!
//! A list that could not be read (a disk tool that failed) is taken from the inventory stored
//! before, so that a failed read is neither stored as the machine having lost its disks nor
//! reported as a change that is undone when it works again.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use time::OffsetDateTime;
use tokio::sync::watch;

use super::{INVENTORY, ensure_store, hours};
use crate::collect::{Redactor, inventory};
use crate::config::Config;
use crate::daemon::blocking::{Blocking, offload};
use crate::daemon::job::{BoxFuture, Context, Job, JobError, JobSpec};
use crate::model::{Event, Inventory};
use crate::store::{InventoryRecord, Store};

/// The longest a reading of the inventory may take: it asks the system for its software.
const LIMIT: Duration = Duration::from_secs(300);

/// What a read found, until the store has it.
struct Pending {
    at: OffsetDateTime,
    inventory: Inventory,
    /// The changes against the inventory stored before.
    events: Vec<Event>,
}

/// The job that reads the inventory.
pub(super) struct InventoryJob {
    spec: JobSpec,
    database: PathBuf,
    redactor: Redactor,
    store: Blocking<Option<Store>>,
    publish: watch::Sender<Option<Arc<Inventory>>>,
    pending: Option<Pending>,
}

impl InventoryJob {
    pub(super) fn new(
        database: PathBuf,
        config: &Config,
        redactor: Redactor,
        publish: watch::Sender<Option<Arc<Inventory>>>,
    ) -> InventoryJob {
        InventoryJob {
            spec: JobSpec {
                name: INVENTORY,
                interval: hours(config.inventory.interval_hours),
                limit: LIMIT,
                essential: false,
            },
            database,
            redactor,
            store: Blocking::new(None),
            publish,
            pending: None,
        }
    }

    /// Reads the machine, fills in what could not be read from the inventory stored before and
    /// works out what changed.
    async fn read(&mut self, now: OffsetDateTime) -> Result<(), JobError> {
        let redactor = self.redactor.clone();
        let collection = offload(move || inventory::collect(&redactor)).await?;
        for (source, reason) in collection.report.problems() {
            tracing::debug!(source, reason, "a source of the inventory is not available");
        }
        let database = self.database.clone();
        let pending = self
            .store
            .run(move |slot| -> Result<Pending, JobError> {
                let store = ensure_store(slot, &database)?;
                let mut collection = collection;
                let previous = store.latest_inventory()?.map(|(_, inventory)| inventory);
                let events = match &previous {
                    Some(previous) => {
                        collection.keep_unreadable_from(previous);
                        inventory::changes(previous, &collection.inventory, now)
                    }
                    None => Vec::new(),
                };
                Ok(Pending {
                    at: now,
                    inventory: collection.inventory,
                    events,
                })
            })
            .await??;
        self.pending = Some(pending);
        Ok(())
    }
}

impl Job for InventoryJob {
    fn spec(&self) -> JobSpec {
        self.spec
    }

    fn step<'a>(&'a mut self, context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            if self.pending.is_none() {
                self.read(context.clock.now()).await?;
            }
            let Some(pending) = &self.pending else {
                return Ok(());
            };
            let (at, current, events) = (
                pending.at,
                pending.inventory.clone(),
                pending.events.clone(),
            );
            let database = self.database.clone();
            let stored = current.clone();
            let recorded = self
                .store
                .run(move |slot| -> Result<InventoryRecord, JobError> {
                    let store = ensure_store(slot, &database)?;
                    if !events.is_empty() {
                        store.record_events(&events, None)?;
                    }
                    Ok(store.record_inventory(at, &stored)?)
                })
                .await??;
            if matches!(recorded, InventoryRecord::Changed { .. }) {
                tracing::info!("the inventory changed");
            }
            self.pending = None;
            let _ = self.publish.send_replace(Some(Arc::new(current)));
            Ok(())
        })
    }
}
