//! Behaviour of synchronisation through its public interface, with real git and local bare
//! repositories as remotes.
//!
//! The local remotes need the test-only transport, which only these tests switch on.

use hostspire::{model, sync};

#[cfg(test)]
mod addresses;
#[cfg(test)]
mod common;
#[cfg(test)]
mod exchange;
#[cfg(test)]
mod files;
#[cfg(test)]
mod identity;
#[cfg(test)]
mod pull;
#[cfg(test)]
mod safety;
