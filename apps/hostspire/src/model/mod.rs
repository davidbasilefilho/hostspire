//! Data contract shared by collection, storage, synchronisation and, later, the app.
//!
//! Types here do no I/O. A reading that a machine cannot provide is absent, never zero.

mod activity;
mod event;
mod inventory;
mod metric;
mod sync;

pub use activity::{Activity, ActivityKind, ProcessUsage, Session, SessionOutcome};
pub use event::{Event, EventKind, Severity};
pub use inventory::{
    Board, Cpu, Disk, Display, Gpu, Inventory, MemoryModule, Os, SecurityState, Software, Toolchain,
};
pub use metric::{Metric, Reading, Sample, Stats, Unit};
pub use sync::{HourDocument, MachineDocument, MinuteRollup, SeriesStats};

pub use time::OffsetDateTime;
pub use uuid::Uuid;

/// Version of the documents written to the data repository.
pub const SYNC_FORMAT: u32 = 1;
