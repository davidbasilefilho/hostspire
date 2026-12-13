//! Collectors for hardware, performance, activity and stability data.
//!
//! The module turns what [`hostspire_platform`] reads into the types of [`crate::model`], and
//! holds everything about that data that does not depend on the operating system:
//!
//! - [`inventory`]: what the machine is made of, and what changed between two inventories.
//! - [`Collector`]: one step per tick, with the readings as a [`Sample`](crate::model::Sample),
//!   the biggest users of CPU, memory and GPU by program, and the sessions that opened, go on and
//!   closed.
//! - [`classify`] and [`Tracker`]: which programs are substantial software (a game, a build, an
//!   application), and the sessions of each, with their grace periods, statistics and series.
//! - [`stability`]: events from the system logs, a [`Cursor`] to resume from, and the markers a
//!   person leaves.
//! - [`SourceReport`]: which sources work and why the others do not.
//!
//! A source that fails never stops the others: its readings are absent, nothing is defaulted
//! to zero, and the report says why.
//!
//! # Privacy
//!
//! No command line, window title, user name, home folder, network address or serial number leaves
//! the module in a returned value. Programs are identified by file name, product name and install
//! folder only, and every text from the system (log entries, reasons, names in the inventory)
//! passes through the [`Redactor`] first.
//!
//! # Passive
//!
//! Nothing here starts a thread, sets a timer, sleeps or retries. The caller's supervisor decides
//! when to call, and time enters as an argument so that tests run on any system. The one thing
//! that runs beside the caller is the frame rate helper, a process that [`hostspire_platform`]
//! starts and replaces by itself when the sampler is given a program for it
//! ([`CollectorConfig::sampler`]).

pub mod classify;
pub mod collector;
pub mod config;
pub mod games;
pub(crate) mod grid;
pub mod inventory;
mod known;
pub mod metrics;
pub mod privacy;
pub mod report;
pub mod session;
pub mod stability;
mod stats;
pub mod tracker;

pub use classify::{Environment, SystemEnvironment};
pub use collector::{Collected, Collector, CollectorConfig, TickSource};
pub use config::{ActivityConfig, Effect, Rule, Rules};
pub use games::{Game, GameLibrary, LoadedGames, Store};
pub use inventory::InventoryCollection;
pub use privacy::Redactor;
pub use report::{Availability, SourceLine, SourceReport};
pub use session::{Context, Program, SeriesPoint, SeriesValue, SessionRecord};
pub use stability::{
    Cursor, CursorError, EventSource, StabilityConfig, StabilityRead, StabilityReader, SystemLogs,
};
pub use tracker::{Live, Moment, Tracker, Update};
