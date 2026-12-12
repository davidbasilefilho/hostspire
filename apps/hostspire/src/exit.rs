//! The exit codes of hostspire, fixed so that scripts and the service manager can rely on them.

use std::process::ExitCode;

/// How a hostspire process ends.
///
/// The numbers never change between versions. Only [`Exit::Failure`] is a reason for the system to
/// start the service again: the other codes say that starting again would end the same way until a
/// person acts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The work was done, or the service stopped because it was asked to. Code 0.
    Success,
    /// Something failed that was not expected. Code 1.
    Failure,
    /// The command line was wrong. Code 2.
    Usage,
    /// The configuration file cannot be used. Code 3.
    Configuration,
    /// Another instance of the service holds the instance lock. Code 4.
    AlreadyRunning,
    /// The database cannot be opened or written. Code 5.
    Storage,
}

impl Exit {
    /// The number the process ends with.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Exit::Success => 0,
            Exit::Failure => 1,
            Exit::Usage => 2,
            Exit::Configuration => 3,
            Exit::AlreadyRunning => 4,
            Exit::Storage => 5,
        }
    }
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> ExitCode {
        ExitCode::from(exit.code())
    }
}
