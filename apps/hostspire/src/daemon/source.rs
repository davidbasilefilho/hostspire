//! What synchronisation publishes, taken from the store.
//!
//! Synchronisation and the store do not know each other. [`StoreSource`] is the adapter between
//! them, used by the synchronisation job of the service and by the commands that publish or
//! preview by hand, so that all of them hand over exactly the same documents.

use crate::model::{OffsetDateTime, Uuid};
use crate::store::{ExportOptions, Exports, Store, StoreError};
use crate::sync::{HourFile, InventoryFile, Pending, Published, Source};

/// The documents of a store, as synchronisation asks for them.
pub struct StoreSource {
    store: Store,
    display_name: String,
    options: ExportOptions,
    /// What the last hand-over left in the store for the next one.
    remaining: usize,
}

impl StoreSource {
    /// A source that reads `store` and says that this machine is called `display_name`. `options`
    /// say what may leave the machine beyond the default, which shares nothing extra.
    #[must_use]
    pub fn new(
        store: Store,
        display_name: impl Into<String>,
        options: ExportOptions,
    ) -> StoreSource {
        StoreSource {
            store,
            display_name: display_name.into(),
            options,
            remaining: 0,
        }
    }

    /// The documents of `exports` with the summary of the machine.
    fn assemble(&self, machine: Uuid, exports: Exports) -> Result<Pending, StoreError> {
        let hours = exports
            .hours
            .into_iter()
            .map(|hour| -> Result<HourFile, StoreError> {
                let session_details = hour
                    .session_details
                    .iter()
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(HourFile {
                    revision: hour.revision,
                    document: hour.document,
                    session_details,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let inventories = exports
            .inventories
            .into_iter()
            .map(|export| InventoryFile {
                at: export.at,
                inventory: export.inventory,
            })
            .collect();
        Ok(Pending {
            machine: self.store.machine_document(
                machine,
                &self.display_name,
                crate::daemon::VERSION,
            )?,
            hours,
            inventories,
        })
    }
}

impl Source for StoreSource {
    type Error = StoreError;

    fn pending(&mut self, machine: Uuid, now: OffsetDateTime) -> Result<Pending, StoreError> {
        let exports = self.store.take_exports(machine, now, self.options)?;
        self.remaining = exports.remaining;
        if exports.skipped > 0 {
            tracing::warn!(
                skipped = exports.skipped,
                "entries that a newer version wrote were left out of what is published"
            );
        }
        self.assemble(machine, exports)
    }

    fn remaining(&self) -> usize {
        self.remaining
    }

    fn preview(&mut self, machine: Uuid, now: OffsetDateTime) -> Result<Pending, StoreError> {
        let exports = self.store.preview_exports(machine, now, self.options)?;
        self.assemble(machine, exports)
    }

    fn published(&mut self, published: &Published) -> Result<(), StoreError> {
        self.store
            .acknowledge(&published.hours, &published.inventories)
    }
}
