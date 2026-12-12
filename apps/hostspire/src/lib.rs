//! Host telemetry: what is in a computer, how it performs during real work, and whether it is stable.
//!
//! This library holds everything that is the same on Windows, Linux and macOS. What depends on the
//! operating system comes from [`hostspire_platform`].
//!
//! - [`model`]: the types that the other modules, the database and the synchronised files share.
//! - [`collect`]: readings, sessions of games, builds and applications, and stability events.
//! - [`store`]: the SQLite database, which is safe to read while the service writes.
//! - [`sync`]: the Git repository that several machines share, one branch each.

pub mod collect;
pub mod model;
pub mod store;
pub mod sync;
