//! Registering hostspire as a per-user background service, with a copy of the executable of its own.
//!
//! [`hostspire_platform`] knows how each system registers a service. This module adds what is the
//! same everywhere: the service does not run the installed command but a copy of the daemon in the
//! data folder, so that `cargo binstall hostspire` can replace the command at any time, on Windows
//! too, and the service updates itself from it (see [`daemon::update`](crate::daemon::update)).
//!
//! Installing registers the service and starts it. Installing again updates the registration and
//! the copy and changes nothing else. Uninstalling removes the registration and the copy and keeps
//! the data. The service is one user's: installing as the administrator is refused, because the
//! folders, the registration and the copy would belong to the wrong user.
//!
//! Stopping, restarting, installing and uninstalling first ask the running service to stop (see
//! [`stop_instance`]) and wait for it, and only then call the system. That is the same on every
//! system, and it is what makes the stop a clean one: a system that ends a program without a
//! window by force would make every stop look like a crash.

use std::env::consts::EXE_SUFFIX;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hostspire_platform::ServiceSpec;

pub use hostspire_platform::{InstallOutcome, Registration, RunState, ServiceStatus};

use crate::config::{Config, ConfigError, UpdateMode};
use crate::daemon::VERSION;
use crate::daemon::stop::{stop_instance, wait_for_instance};
use crate::daemon::update::{self, Placed, UpdateError};
use crate::paths::{Paths, create_private_dir, replace_private};

/// The name of the registration, the same on every system.
pub const NAME: &str = "hostspire";

/// What the service says about itself to the system.
const DESCRIPTION: &str = "hostspire telemetry service";

/// How long a service that the system said it started has to run. The systems start it at once; a
/// machine that is busy, such as one that was just turned on, takes a few seconds.
const START_PATIENCE: Duration = Duration::from_secs(20);

/// Why the system can run something else than this command installed. A packaged Windows app, and what
/// it starts, sees a copy of its own of the folders of the user's applications.
const OTHER_FILES: &str = if cfg!(windows) {
    ", and if this command ran inside another app, such as an editor or an assistant from a package, run it again from a terminal of its own, because such an app keeps the files of hostspire to itself"
} else {
    ""
};

/// What `service install` is asked to do besides registering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InstallOptions {
    /// Sets `updates = "auto"` in the configuration, so that the service installs new stable
    /// releases by itself.
    pub auto_update: bool,
}

/// What `service install` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Installed {
    /// What happened to the registration.
    pub registration: InstallOutcome,
    /// What happened to the service's own copy of the executable.
    pub executable: InstallOutcome,
    /// Whether the service was started now; it is not when it was already running.
    pub started: bool,
    /// Whether the configuration file was written to set `updates = "auto"`. Its comments are
    /// replaced by the documentation of every key.
    pub configuration_written: bool,
}

/// Why a service operation failed. Every message says what failed and what to do.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The system's service mechanism refused.
    #[error(transparent)]
    Platform(#[from] hostspire_platform::ServiceError),
    /// There is no daemon executable next to this command to make the service's copy from.
    #[error(
        "the daemon executable `hostspired` is not next to this command; reinstall hostspire with `cargo binstall hostspire`"
    )]
    DaemonMissing,
    /// The location of this command is unknown.
    #[error("the location of this command cannot be found: {0}; run it by its full path")]
    CurrentExecutable(#[source] io::Error),
    /// A file of the service could not be written.
    #[error("{action}: {source}; check that the data folder is writable and has room")]
    Io {
        /// What was being done.
        action: &'static str,
        /// The cause.
        source: io::Error,
    },
    /// The configuration could not be written.
    #[error(transparent)]
    Configuration(#[from] ConfigError),
    /// The service's own copy of the executable could not be put in place.
    #[error(transparent)]
    Update(#[from] UpdateError),
    /// The command runs as the administrator.
    #[error(
        "hostspire runs as the service of one user, and this command runs as the administrator, so the service would belong to the wrong user; run it again as the user who is to be measured"
    )]
    Administrator,
    /// The system accepted the start, and no service runs.
    #[error(
        "the system was asked to start the service, and it does not run; `hostspire service status` says where its log files are{}",
        OTHER_FILES
    )]
    DidNotStart,
}

fn io_error(action: &'static str) -> impl Fn(io::Error) -> Error {
    move |source| Error::Io { action, source }
}

/// What the system is told about the service: the copy in the data folder, run without arguments.
fn spec(paths: &Paths) -> ServiceSpec {
    ServiceSpec {
        name: NAME.to_owned(),
        program: paths.service_executable(),
        arguments: Vec::new(),
        description: DESCRIPTION.to_owned(),
    }
}

/// The daemon executable that sits next to the running command, where `cargo install` and
/// `cargo binstall` put it.
fn installed_daemon() -> Result<PathBuf, Error> {
    let command = std::env::current_exe().map_err(Error::CurrentExecutable)?;
    let daemon = command.with_file_name(format!("hostspired{EXE_SUFFIX}"));
    if daemon.is_file() {
        Ok(daemon)
    } else {
        Err(Error::DaemonMissing)
    }
}

/// Puts a copy of `installed` where the service runs it from: nothing is changed when the copy is
/// already the same file, a running copy is replaced by renaming and kept as the previous one, and
/// a copy that is still on trial is left as it is (see [`update::place_copy`]).
fn place_copy(paths: &Paths, installed: &Path) -> Result<InstallOutcome, Error> {
    Ok(match update::place_copy(paths, installed, VERSION)? {
        Placed::Created => InstallOutcome::Created,
        Placed::Replaced => InstallOutcome::Updated,
        Placed::Unchanged | Placed::Deferred => InstallOutcome::Unchanged,
    })
}

/// Whether this process runs as the administrator of a Linux or macOS machine, which is whose
/// files it makes. Windows has no such user to refuse: the service is a task of the user who
/// registers it, elevated or not.
#[cfg(unix)]
fn is_administrator() -> bool {
    use std::os::unix::fs::MetadataExt;

    // The owner of a file that this process makes is the user it runs as.
    let marker = std::env::temp_dir().join(format!(".hostspire-{}", uuid::Uuid::new_v4().simple()));
    let owner = fs::File::create_new(&marker)
        .and_then(|file| file.metadata())
        .map(|metadata| metadata.uid());
    let _ = fs::remove_file(&marker);
    matches!(owner, Ok(0))
}

#[cfg(not(unix))]
fn is_administrator() -> bool {
    false
}

/// Registers the service with a copy of the daemon of its own and starts it.
///
/// `config` is the configuration that was loaded; with [`InstallOptions::auto_update`] it is
/// written back with `updates = "auto"`.
///
/// A service that runs is asked to stop first, so that the new copy starts from a stopped one. The
/// system is kept from starting it meanwhile, and starts it again when the installation fails.
///
/// # Errors
///
/// [`Error::Administrator`] when the command runs as the administrator,
/// [`Error::DaemonMissing`] when there is no `hostspired` next to this command,
/// [`Error::Io`] when the file that names the installed command cannot be written,
/// [`Error::Update`] when the copy cannot be put in place,
/// [`Error::Configuration`] when the configuration cannot be written, [`Error::Platform`] when the
/// system refuses to register or start the service, and [`Error::DidNotStart`] when it accepted and
/// the service does not run.
pub fn install(
    paths: &Paths,
    config: &Config,
    options: InstallOptions,
) -> Result<Installed, Error> {
    if is_administrator() {
        return Err(Error::Administrator);
    }
    let installed = installed_daemon()?;
    let held = hold();
    let result = replace(paths, config, options, &installed, held);
    if result.is_err() && held {
        let _ = hostspire_platform::start(NAME);
    }
    let done = result?;
    confirm(paths)?;
    Ok(done)
}

/// Makes sure that the service runs after the system said that it started it.
fn confirm(paths: &Paths) -> Result<(), Error> {
    if wait_for_instance(paths, START_PATIENCE) {
        Ok(())
    } else {
        Err(Error::DidNotStart)
    }
}

/// Keeps the system from starting the service between the moment it ends because it was asked to
/// and the moment a command is done with it: on Windows a trigger fires every minute, and the
/// instance it started would be ended by force. Returns whether the system has to be told to start
/// it again. One that cannot be kept is only started too early, which is no reason to refuse.
fn hold() -> bool {
    hostspire_platform::hold(NAME).unwrap_or(false)
}

/// Stops the service, puts the copy of `installed` in place, registers it and starts it. `held` says
/// that the system was kept from starting it and has to be told to again.
fn replace(
    paths: &Paths,
    config: &Config,
    options: InstallOptions,
    installed: &Path,
    held: bool,
) -> Result<Installed, Error> {
    if !stop_instance(paths) {
        // It did not end when asked, so the system ends it; nothing is registered yet on a first
        // install, which is no reason to stop.
        let _ = hostspire_platform::stop(NAME);
    }
    let executable = place_copy(paths, installed)?;
    update::write_installed_command(paths, installed)
        .map_err(io_error("the installed command cannot be remembered"))?;
    let configuration_written = options.auto_update && config.updates != UpdateMode::Auto;
    if configuration_written {
        let updated = Config {
            updates: UpdateMode::Auto,
            ..config.clone()
        };
        if let Some(folder) = paths.config_file().parent() {
            create_private_dir(folder).map_err(io_error(
                "the folder of the configuration cannot be created",
            ))?;
        }
        replace_private(paths.config_file(), updated.to_toml()?.as_bytes())
            .map_err(io_error("the configuration cannot be written"))?;
    }
    let spec = spec(paths);
    let registration = hostspire_platform::install(&spec)?;
    let started = hostspire_platform::status(&spec)?.run != RunState::Running;
    if started || held {
        hostspire_platform::start(NAME)?;
    }
    Ok(Installed {
        registration,
        executable,
        started,
        configuration_written,
    })
}

/// Stops the service, removes its registration and its own copy of the executable, and keeps the
/// data.
///
/// # Errors
///
/// [`Error::Platform`] when the system refuses. The copies are removed as far as they can be: one
/// that is still in use is left and goes with the data folder.
pub fn uninstall(paths: &Paths) -> Result<(), Error> {
    let _ = hold();
    // Whether or not it ended when asked, the system ends what is left.
    let _ = stop_instance(paths);
    hostspire_platform::uninstall(NAME)?;
    for file in [
        paths.service_executable(),
        paths.staged_executable(),
        paths.previous_executable(),
        paths.installed_command(),
        paths.update_state(),
        paths.update_lock(),
        paths.stop_request(),
        paths.watchdog(),
    ] {
        let _ = fs::remove_file(file);
    }
    Ok(())
}

/// Starts the service now and waits until it runs.
///
/// # Errors
///
/// [`Error::Platform`] when nothing is registered or the system refuses, and [`Error::DidNotStart`]
/// when it accepted and the service does not run.
pub fn start(paths: &Paths) -> Result<(), Error> {
    hostspire_platform::start(NAME)?;
    confirm(paths)
}

/// Asks the service to stop and waits for it to end, for at most twelve seconds, then keeps it
/// stopped until [`start`]. A service that does not end when asked is ended by the system.
///
/// # Errors
///
/// [`Error::Platform`] when nothing is registered or the system refuses.
pub fn stop(paths: &Paths) -> Result<(), Error> {
    let _ = hold();
    // Whether or not it ended when asked, the system ends what is left.
    let _ = stop_instance(paths);
    Ok(hostspire_platform::stop(NAME)?)
}

/// Asks the service to stop and waits for it to end, then starts it again.
///
/// # Errors
///
/// As [`stop`] and [`start`].
pub fn restart(paths: &Paths) -> Result<(), Error> {
    let held = hold();
    let _ = stop_instance(paths);
    let result = hostspire_platform::restart(NAME);
    if result.is_err() && held {
        let _ = hostspire_platform::start(NAME);
    }
    result?;
    confirm(paths)
}

/// Whether the service is registered for this data folder: the registration runs the copy of the
/// executable that is in it, however old the registration is. Its name is the same for every data
/// folder of a user, so one that runs another copy belongs to another installation, and nothing here
/// may take it away. A registration that cannot be read counts as none.
#[must_use]
pub fn is_registered(paths: &Paths) -> bool {
    hostspire_platform::registration(&spec(paths))
        .is_ok_and(|registration| runs_the_copy_of(paths, &registration))
}

/// Whether `registration` runs the copy of the executable in the data folder of `paths`.
fn runs_the_copy_of(paths: &Paths, registration: &Registration) -> bool {
    match registration {
        Registration::Current => true,
        Registration::Stale {
            registered_program: Some(program),
        } => {
            let own = paths.service_executable();
            if cfg!(windows) {
                own.to_string_lossy().eq_ignore_ascii_case(program)
            } else {
                own == Path::new(program)
            }
        }
        Registration::NotInstalled
        | Registration::Stale {
            registered_program: None,
        } => false,
    }
}

/// Compares the registration with what this version would write and says whether the service
/// runs, and whether the copy it points to exists.
///
/// # Errors
///
/// [`Error::Platform`] when the system cannot be asked.
pub fn status(paths: &Paths) -> Result<ServiceStatus, Error> {
    Ok(hostspire_platform::status(&spec(paths))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: the service of another data folder taken for the one of this folder, so that
    // a setup in a folder of its own, such as one of the tests, stops and removes the service that
    // the person really uses.
    #[test]
    fn only_a_registration_that_runs_the_copy_of_this_folder_is_its_own() {
        let root = std::env::temp_dir();
        let paths = Paths::under(root.join("one"));
        let runs = |program: PathBuf| Registration::Stale {
            registered_program: Some(program.to_string_lossy().into_owned()),
        };

        assert!(runs_the_copy_of(&paths, &Registration::Current));
        assert!(runs_the_copy_of(&paths, &runs(paths.service_executable())));

        let other = Paths::under(root.join("other"));
        assert!(!runs_the_copy_of(&paths, &runs(other.service_executable())));
        assert!(!runs_the_copy_of(&paths, &Registration::NotInstalled));
        let unreadable = Registration::Stale {
            registered_program: None,
        };
        assert!(!runs_the_copy_of(&paths, &unreadable));
    }
}
