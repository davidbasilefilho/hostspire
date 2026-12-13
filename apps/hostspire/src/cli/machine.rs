//! Who this machine is in the data repository, as the service decides it.
//!
//! The service recognises the machine by the id in `machine-id.json` of the data folder, whose
//! hardware fingerprint comes from the inventory, and names it in `machine.json`. The commands
//! that publish by hand must give the same answers, or the history of the machine would split
//! in two.

use serde::Deserialize;

use crate::config::SyncSettings;
use crate::model::{Inventory, Uuid};
use crate::paths::Paths;

/// The part of `machine-id.json` that tells the id.
#[derive(Deserialize)]
struct Stored {
    machine: Uuid,
}

/// The id this machine has been given, read without creating or changing anything. `None` until
/// the first synchronisation gives it one.
#[must_use]
pub fn peek(paths: &Paths) -> Option<Uuid> {
    let bytes = std::fs::read(paths.data_dir().join("machine-id.json")).ok()?;
    serde_json::from_slice::<Stored>(&bytes)
        .ok()
        .map(|stored| stored.machine)
}

/// What tells this machine from another without naming a person: the board and the processor.
#[must_use]
pub fn fingerprint(inventory: &Inventory) -> String {
    format!(
        "{}|{}|{}",
        inventory.board.vendor.as_deref().unwrap_or_default(),
        inventory.board.model.as_deref().unwrap_or_default(),
        inventory.cpu.model,
    )
}

/// The name other machines see for this one: the configured name, or `machine-` and the start of
/// the id.
#[must_use]
pub fn display_name(settings: &SyncSettings, machine: Uuid) -> String {
    let name = settings.machine_name.trim();
    if name.is_empty() {
        let short: String = machine.simple().to_string().chars().take(8).collect();
        format!("machine-{short}")
    } else {
        name.to_owned()
    }
}
