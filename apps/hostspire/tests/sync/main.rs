//! Behaviour of synchronisation through its public interface, with real git and local bare
//! repositories as remotes.
//!
//! The local remotes need the test-only transport, which only these tests switch on.

use hostspire::{model, sync};

mod addresses;
mod common;
mod exchange;
mod files;
mod identity;
mod pull;
mod safety;
