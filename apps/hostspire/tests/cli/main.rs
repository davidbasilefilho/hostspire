//! Behaviour of the command line as a person or a script meets it: the program is run against a
//! home folder of its own, and what the tests check is what it prints, where it prints it and how
//! it ends.

use hostspire::{model, store};

#[cfg(test)]
mod common;
#[cfg(test)]
mod envelope;
#[cfg(test)]
mod export;
#[cfg(test)]
mod failures;
#[cfg(test)]
mod history;
#[cfg(test)]
mod machine;
#[cfg(test)]
mod setup;
#[cfg(test)]
mod sync;
