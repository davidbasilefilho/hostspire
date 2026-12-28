//! Host telemetry: what is in a computer, how it performs during real work, and whether it is stable.
//!
//! This library holds everything that is the same on Windows, Linux and macOS. What depends on the
//! operating system comes from [`hostspire_platform`].
//!
//! - [`model`]: the types that the other modules, the database and the synchronised files share.
//! - [`collect`]: readings, sessions of games, builds and applications, and stability events.
//! - [`store`]: the SQLite database, which is safe to read while the service writes.
//! - [`sync`]: the Git repository that several machines share, one branch each.
//!
//! The `app` feature, on by default, adds the service and the command line: [`daemon`], [`cli`], [`service`],
//! [`config`], [`paths`], [`logging`] and [`exit`]. A program that only reads the data turns it off.

#[cfg(feature = "app")]
pub mod cli;
pub mod collect;
#[cfg(feature = "app")]
pub mod config;
#[cfg(feature = "app")]
pub mod daemon;
#[cfg(feature = "app")]
pub mod exit;
#[cfg(feature = "app")]
pub mod logging;
pub mod model;
#[cfg(feature = "app")]
pub mod paths;
#[cfg(feature = "app")]
pub mod service;
pub mod store;
pub mod sync;
