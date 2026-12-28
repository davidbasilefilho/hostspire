//! The exit codes of hostspire, fixed so that scripts and the service manager can rely on them.

use std::process::ExitCode;

/// How a hostspire process ends.
///
/// The numbers never change between versions. Code 1 says that starting again may work, and the
/// other codes say that it would end the same way until a person acts. What the system does with a
/// code differs, because each service manager has its own rules:
///
/// - On Linux the unit restarts the service after code 1 or a crash, thirty seconds later and at
///   most three times in ten minutes, and never after codes 2 to 5.
/// - On macOS the agent restarts the service after every code except 0, thirty seconds later and
///   without a limit.
/// - On Windows the task starts the service again within a minute after any code, unless
///   `hostspire service stop` turned the task off.
///
/// So the service never relies on the system to stay down: a code other than 1 means that the
/// cause is written in the log, and on macOS and Windows the next start meets it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The work was done, or the service stopped because it was asked to. Code 0.
    Success,
    /// Something failed that was not expected, or the database was busy for too long. Code 1.
    Failure,
    /// The command line was wrong. Code 2.
    Usage,
    /// The configuration file cannot be used. Code 3.
    Configuration,
    /// Another instance of the service holds the instance lock. Code 4.
    AlreadyRunning,
    /// The data cannot be used at all: the database is not one, cannot be opened or written, was
    /// written by a newer version, or the folders of the user are unknown. Code 5.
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
