//! The jobs of the service, wired together.
//!
//! Each job is a [`Job`] that the one supervisor runs. They exchange data through bounded channels
//! and never share a lock across an await:
//!
//! - `stability` hands the events it read, with the cursor that goes with them, to `sampling`,
//!   which ties them to the sessions they ended and stores them together with the cursor, so that
//!   a crash can never move the cursor past events that were not stored;
//! - `inventory` publishes the inventory it read, which `sampling` gives to the collector and
//!   `synchronisation` uses to recognise the machine;
//! - `sampling` publishes whether a game or a build is running, which `updates` waits for;
//! - `updates` asks the life cycle to restart the service after it put a new copy in place;
//! - `heartbeat` reads the report of every job from the supervisor.

mod heartbeat;
mod inventory;
mod packing;
mod sampling;
mod stability;
mod synchronisation;
mod updates;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use super::job::{Job, JobError};
use super::supervisor::{JobReport, Sanitizer};
use super::update::Updater;
use crate::collect::Redactor;
use crate::config::Config;
use crate::model::{Event, Inventory};
use crate::paths::Paths;
use crate::store::Store;

/// The name of the job that reads the machine and follows what runs on it.
pub(super) const SAMPLING: &str = "sampling";
/// The name of the job that writes the heartbeat and the state of every job.
pub(super) const HEARTBEAT: &str = "heartbeat";
/// The name of the job that reads the system logs.
pub(super) const STABILITY: &str = "stability";
/// The name of the job that reads the hardware and software.
pub(super) const INVENTORY: &str = "inventory";
/// The name of the job that packs finished hours and deletes what is too old.
pub(super) const PACKING: &str = "packing";
/// The name of the job that shares the data with the other machines.
pub(super) const SYNCHRONISATION: &str = "sync";
/// The name of the job that looks after new versions.
pub(super) const UPDATES: &str = "updates";

/// The name under which the position in the system logs is stored.
const STABILITY_CURSOR: &str = "stability";

/// How many readings of the logs wait for the sampling job at most.
const HANDOVERS: usize = 8;

/// Events read from the system logs, with the cursor to store once they are stored.
pub(super) struct Handover {
    pub(super) events: Vec<Event>,
    pub(super) cursor: String,
}

/// A request to restart the service so that a new copy of the executable runs.
#[derive(Debug, Clone, Copy)]
pub(super) struct Restart;

/// What the jobs are built from.
pub(super) struct Wiring {
    pub(super) paths: Paths,
    pub(super) config: Config,
    pub(super) redactor: Redactor,
    /// Present when this process is the copy that the service registers.
    pub(super) updater: Option<Arc<Updater>>,
    /// The reports of the jobs, which the supervisor fills.
    pub(super) reports: watch::Receiver<Vec<JobReport>>,
}

/// The jobs, and what the life cycle listens to.
pub(super) struct Built {
    pub(super) jobs: Vec<Box<dyn Job>>,
    pub(super) restart: mpsc::Receiver<Restart>,
}

/// Builds every job the configuration asks for.
pub(super) fn build(wiring: Wiring) -> Built {
    let Wiring {
        paths,
        config,
        redactor,
        updater,
        reports,
    } = wiring;
    let database = paths.database();
    // What the jobs log themselves, such as the errors of a tool that they ran.
    let sanitize: Sanitizer = {
        let redactor = redactor.clone();
        Arc::new(move |text: &str| redactor.text(text))
    };
    let (events_sender, events_receiver) = mpsc::channel(HANDOVERS);
    let (inventory_sender, inventory_receiver) = watch::channel::<Option<Arc<Inventory>>>(None);
    // Until the sampling job says otherwise, something may be running.
    let (busy_sender, busy_receiver) = watch::channel(true);
    let (restart_sender, restart_receiver) = mpsc::channel(1);

    let mut jobs: Vec<Box<dyn Job>> = vec![
        Box::new(sampling::Sampling::new(
            database.clone(),
            &config,
            events_receiver,
            inventory_receiver.clone(),
            busy_sender,
        )),
        Box::new(heartbeat::Heartbeat::new(database.clone(), reports)),
        Box::new(stability::Stability::new(
            database.clone(),
            &config,
            redactor.clone(),
            events_sender,
        )),
        Box::new(inventory::InventoryJob::new(
            database.clone(),
            &config,
            redactor,
            inventory_sender,
        )),
        Box::new(packing::Packing::new(database.clone(), &config)),
    ];
    if !config.sync.remote.trim().is_empty() {
        jobs.push(Box::new(synchronisation::Synchronisation::new(
            &paths,
            &config,
            inventory_receiver,
        )));
    }
    if let Some(updater) = updater {
        jobs.push(Box::new(updates::Updates::new(
            database,
            &config,
            updater,
            busy_receiver,
            restart_sender,
            sanitize,
        )));
    }
    Built {
        jobs,
        restart: restart_receiver,
    }
}

/// The store kept in `slot`, opened the first time it is asked for. A step that failed to open it
/// asks again at its next try.
fn ensure_store<'a>(
    slot: &'a mut Option<Store>,
    database: &Path,
) -> Result<&'a mut Store, JobError> {
    if slot.is_none() {
        *slot = Some(Store::open(database)?);
    }
    slot.as_mut()
        .ok_or_else(|| JobError::failed("storage", "the database was not opened"))
}

/// `count` minutes.
fn minutes(count: u32) -> Duration {
    Duration::from_secs(u64::from(count) * 60)
}

/// `count` hours.
fn hours(count: u32) -> Duration {
    Duration::from_secs(u64::from(count) * 3600)
}
