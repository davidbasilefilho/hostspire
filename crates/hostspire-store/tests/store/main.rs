//! Behaviour of the store through its public interface.
//!
//! The two aliases below are the only place that names the crates, so the tests keep working
//! unchanged when the store becomes a module of the `hostspire` library.

use hostspire_model as model;
use hostspire_store as store;

#[cfg(test)]
mod common;
#[cfg(test)]
mod concurrent;
#[cfg(test)]
mod export;
#[cfg(test)]
mod footprint;
#[cfg(test)]
mod programs;
#[cfg(test)]
mod queries;
#[cfg(test)]
mod read;
#[cfg(test)]
mod rollups;
#[cfg(test)]
mod storage;
