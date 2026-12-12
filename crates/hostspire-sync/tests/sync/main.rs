//! Behaviour of synchronisation through its public interface, with real git and local bare
//! repositories as remotes.
//!
//! The two aliases below are the only place that names the crates, so the tests keep working
//! unchanged when synchronisation becomes a module of the `hostspire` library. The local remotes
//! need the test-only transport, which only these tests switch on.

use hostspire_model as model;
use hostspire_sync as sync;

mod addresses;
mod common;
mod exchange;
mod files;
mod identity;
mod pull;
mod safety;
