//! The single instance lock: a second service exits with its own code and changes nothing.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;

use crate::paths::Paths;

/// Why the lock was not taken.
#[derive(Debug)]
pub(super) enum LockError {
    /// Another instance holds it.
    AlreadyRunning,
    /// The data folder or the lock file cannot be used.
    Unusable(io::Error),
}

/// The lock of the data folder, held for as long as the value lives. The system releases it when
/// the process ends, whatever the way, so a crash never leaves a lock behind.
#[derive(Debug)]
pub(super) struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    /// Creates the data folder if needed and takes the lock without waiting.
    pub(super) fn acquire(paths: &Paths) -> Result<InstanceLock, LockError> {
        fs::create_dir_all(paths.data_dir()).map_err(LockError::Unusable)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(paths.lock_file())
            .map_err(LockError::Unusable)?;
        match file.try_lock() {
            Ok(()) => Ok(InstanceLock { _file: file }),
            Err(TryLockError::WouldBlock) => Err(LockError::AlreadyRunning),
            Err(TryLockError::Error(error)) => Err(LockError::Unusable(error)),
        }
    }
}
