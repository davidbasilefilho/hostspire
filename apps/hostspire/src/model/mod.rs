//! Data contract shared by collection, storage, synchronisation and, later, the app.
//!
//! Types here do no I/O. A reading that a machine cannot provide is absent, never zero.

mod activity;
mod event;
mod inventory;
pub(crate) mod lenient;
mod metric;
mod sync;

pub use activity::{Activity, ActivityKind, ProcessUsage, Session, SessionOutcome};
pub use event::{Event, EventKind, Severity};
pub use inventory::{
    Board, Cpu, Disk, Display, Gpu, Inventory, MemoryModule, Os, SecurityState, Software, Toolchain,
};
pub use metric::{Metric, Reading, Sample, Stats, Unit};
pub use sync::{ForegroundStats, HourDocument, MachineDocument, MinuteRollup, SeriesStats};

pub use time::OffsetDateTime;
pub use uuid::Uuid;

/// Version of the documents written to the data repository.
///
/// A reader refuses a document with a higher version than its own and reads every other one. Raise it
/// when a version that does not know the change would read a document and be wrong or misleading:
///
/// - a field changes its meaning or its unit;
/// - a field that readers need becomes required;
/// - the layout or the paths of the files change;
/// - leaving out a name it does not know would make what remains read as something else.
///
/// Do not raise it for a metric, an event kind, a severity, an activity kind or a session outcome that
/// is added: an older reader leaves such an entry out and counts it, and keeps the rest.
pub const SYNC_FORMAT: u32 = 1;
