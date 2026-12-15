//! The single instance lock: a second service exits with its own code and changes nothing.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use crate::paths::{Paths, create_private_dir, replace_private};

/// How long a lock that is held is waited for before it counts as another instance. A command
/// that looks at the lock (see [`is_held`]) holds it for an instant, and must not make a service
/// that starts at that moment leave with a code that no system starts again.
const PATIENCE: Duration = Duration::from_millis(500);

/// How often the held lock is tried again within [`PATIENCE`].
const RETRY: Duration = Duration::from_millis(50);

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
    /// The file in which this instance said who it is, once it did.
    announced: Option<PathBuf>,
}

impl InstanceLock {
    /// Creates the data folder if needed and takes the lock, waiting a moment for a lock that is
    /// held only for a look.
    pub(super) fn acquire(paths: &Paths) -> Result<InstanceLock, LockError> {
        InstanceLock::acquire_waiting(paths, thread::sleep)
    }

    /// [`InstanceLock::acquire`] with `wait` to let time pass between two tries.
    fn acquire_waiting(
        paths: &Paths,
        mut wait: impl FnMut(Duration),
    ) -> Result<InstanceLock, LockError> {
        create_private_dir(paths.data_dir()).map_err(LockError::Unusable)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(paths.lock_file())
            .map_err(LockError::Unusable)?;
        let mut waited = Duration::ZERO;
        loop {
            match file.try_lock() {
                Ok(()) => {
                    // An instance that was ended by force left its name, which is not this one's:
                    // whoever reads it would take that instance for the one that holds the lock.
                    let _ = fs::remove_file(paths.instance_file());
                    return Ok(InstanceLock {
                        _file: file,
                        announced: None,
                    });
                }
                Err(TryLockError::WouldBlock) if waited < PATIENCE => {
                    wait(RETRY);
                    waited += RETRY;
                }
                Err(TryLockError::WouldBlock) => return Err(LockError::AlreadyRunning),
                Err(TryLockError::Error(error)) => return Err(LockError::Unusable(error)),
            }
        }
    }

    /// Says who this instance is, in a file of its own because a locked file cannot be read on
    /// every system, and drops the request to stop that an earlier instance left. Returns the
    /// name that a request to stop uses.
    ///
    /// # Errors
    ///
    /// The error of the file system when the name cannot be written; the instance then cannot be
    /// asked to stop by name and the system's own way of stopping a service applies.
    pub(super) fn announce(&mut self, paths: &Paths) -> io::Result<String> {
        // Whatever is asked of the instances before this one is not asked of this one.
        let _ = fs::remove_file(paths.stop_request());
        let id = uuid::Uuid::new_v4().simple().to_string();
        let file = paths.instance_file();
        replace_private(&file, id.as_bytes())?;
        self.announced = Some(file);
        Ok(id)
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // The name goes before the lock does, so that nothing reads the name of an instance that
        // has ended.
        if let Some(file) = self.announced.take() {
            let _ = fs::remove_file(file);
        }
    }
}

/// Whether an instance of the service holds the lock now, for a command that wants one to stop.
///
/// # Errors
///
/// The error of the file system when the lock file cannot be opened or tried.
pub(super) fn is_held(paths: &Paths) -> io::Result<bool> {
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .open(paths.lock_file())
    {
        Ok(file) => file,
        // Without a lock file no instance ever ran here.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lock file of `paths`, locked as another process would.
    fn held(paths: &Paths) -> File {
        create_private_dir(paths.data_dir()).expect("the data folder");
        let file = File::create(paths.lock_file()).expect("the lock file");
        file.try_lock().expect("a lock that nobody holds");
        file
    }

    // Mistake caught: a service that gives up because a command looked at the lock at the moment it
    // started, which no system answers with another start; or one that waits for ever beside an
    // instance that runs.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_look_at_the_lock_is_waited_out_and_an_instance_is_not() {
        let root = tempfile::tempdir().expect("a temporary folder");
        let paths = Paths::under(root.path());

        let mut look = Some(held(&paths));
        let taken = InstanceLock::acquire_waiting(&paths, |_| drop(look.take()));
        assert!(taken.is_ok(), "the look was over after one wait");
        drop(taken);

        let _instance = held(&paths);
        let mut waited = Duration::ZERO;
        let refused = InstanceLock::acquire_waiting(&paths, |time| waited += time);
        assert!(matches!(refused, Err(LockError::AlreadyRunning)));
        assert_eq!(waited, PATIENCE);
    }
}
