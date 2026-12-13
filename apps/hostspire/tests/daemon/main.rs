//! Behaviour of the daemon through its public interface: the supervisor and the jobs it runs, the
//! configuration, updates, waking from sleep and the life cycle.

#[cfg(test)]
mod common;
#[cfg(test)]
mod config;
#[cfg(test)]
mod lifecycle;
#[cfg(test)]
mod supervisor;
#[cfg(test)]
mod updates;
#[cfg(test)]
mod wake;
