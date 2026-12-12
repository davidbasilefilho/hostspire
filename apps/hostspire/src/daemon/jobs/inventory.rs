//! Reading the hardware and software of the machine.
//!
//! The inventory is stored only when it changed, and a change produces an event with the old and
//! the new value, so that a shift in performance can be tied to its cause. The events wait in the
//! job until the store has them, so a step that fails after storing the inventory does not lose
//! them: the inventory would then be unchanged and nothing would produce them again.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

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

/// The job that reads the inventory.
pub(super) struct InventoryJob {
    spec: JobSpec,
    database: PathBuf,
    redactor: Redactor,
    store: Blocking<Option<Store>>,
    publish: watch::Sender<Option<Arc<Inventory>>>,
    unrecorded: Vec<Event>,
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
            unrecorded: Vec::new(),
        }
    }

    /// Stores the events of changes that are waiting.
    async fn store_events(&mut self) -> Result<(), JobError> {
        if self.unrecorded.is_empty() {
            return Ok(());
        }
        let events = self.unrecorded.clone();
        let database = self.database.clone();
        self.store
            .run(move |slot| -> Result<(), JobError> {
                ensure_store(slot, &database)?.record_events(&events, None)?;
                Ok(())
            })
            .await??;
        self.unrecorded.clear();
        Ok(())
    }
}

impl Job for InventoryJob {
    fn spec(&self) -> JobSpec {
        self.spec
    }

    fn step<'a>(&'a mut self, context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            self.store_events().await?;
            let redactor = self.redactor.clone();
            let collection = offload(move || inventory::collect(&redactor)).await?;
            for (source, reason) in collection.report.problems() {
                tracing::debug!(source, reason, "a source of the inventory is not available");
            }
            let current = collection.inventory;
            let now = context.clock.now();
            let database = self.database.clone();
            let to_store = current.clone();
            let recorded = self
                .store
                .run(move |slot| -> Result<InventoryRecord, JobError> {
                    Ok(ensure_store(slot, &database)?.record_inventory(now, &to_store)?)
                })
                .await??;
            if let InventoryRecord::Changed { previous } = recorded {
                self.unrecorded
                    .extend(inventory::changes(&previous, &current, now));
                tracing::info!(events = self.unrecorded.len(), "the inventory changed");
            }
            self.store_events().await?;
            let _ = self.publish.send_replace(Some(Arc::new(current)));
            Ok(())
        })
    }
}
