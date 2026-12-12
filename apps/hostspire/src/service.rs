//! Registering hostspire as a per-user background service, with a copy of the executable of its own.
//!
//! [`hostspire_platform`] knows how each system registers a service. This module adds what is the
//! same everywhere: the service does not run the installed command but a copy of the daemon in the
//! data folder, so that `cargo binstall hostspire` can replace the command at any time, on Windows
//! too, and the service updates itself from it (see [`daemon::update`](crate::daemon::update)).
//!
//! Installing registers the service and starts it. Installing again updates the registration and
//! the copy and changes nothing else. Uninstalling removes the registration and the copy and keeps
//! the data.

use std::env::consts::EXE_SUFFIX;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use hostspire_platform::{ServiceSpec, replace_executable};

pub use hostspire_platform::{InstallOutcome, Registration, RunState, ServiceStatus};

use crate::config::{Config, ConfigError, UpdateMode};
use crate::daemon::update;
use crate::paths::Paths;

/// The name of the registration, the same on every system.
pub const NAME: &str = "hostspire";

/// What the service says about itself to the system.
const DESCRIPTION: &str = "hostspire telemetry service";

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
/// already the same file, and a running copy is replaced by renaming.
fn place_copy(paths: &Paths, installed: &Path) -> Result<InstallOutcome, Error> {
    let target = paths.service_executable();
    fs::create_dir_all(paths.bin_dir()).map_err(io_error(
        "the folder of the service's copy cannot be created",
    ))?;
    let existing = fs::read(&target).ok();
    let wanted = fs::read(installed).map_err(io_error("the daemon executable cannot be read"))?;
    if existing.as_deref() == Some(wanted.as_slice()) {
        return Ok(InstallOutcome::Unchanged);
    }
    let staged = paths.staged_executable();
    fs::copy(installed, &staged).map_err(io_error("the daemon executable cannot be copied"))?;
    if existing.is_some() {
        replace_executable(&target, &staged, &paths.previous_executable())?;
        Ok(InstallOutcome::Updated)
    } else {
        fs::rename(&staged, &target)
            .map_err(io_error("the daemon executable cannot be put in place"))?;
        Ok(InstallOutcome::Created)
    }
}

/// Registers the service with a copy of the daemon of its own and starts it.
///
/// `config` is the configuration that was loaded; with [`InstallOptions::auto_update`] it is
/// written back with `updates = "auto"`.
///
/// # Errors
///
/// [`Error::DaemonMissing`] when there is no `hostspired` next to this command,
/// [`Error::Io`] when the copy or the file that names the installed command cannot be written,
/// [`Error::Configuration`] when the configuration cannot be written, and [`Error::Platform`] when
/// the system refuses to register or start the service.
pub fn install(
    paths: &Paths,
    config: &Config,
    options: InstallOptions,
) -> Result<Installed, Error> {
    let installed = installed_daemon()?;
    let executable = place_copy(paths, &installed)?;
    update::write_installed_command(paths, &installed)
        .map_err(io_error("the installed command cannot be remembered"))?;
    let configuration_written = options.auto_update && config.updates != UpdateMode::Auto;
    if configuration_written {
        let updated = Config {
            updates: UpdateMode::Auto,
            ..config.clone()
        };
        if let Some(folder) = paths.config_file().parent() {
            fs::create_dir_all(folder).map_err(io_error(
                "the folder of the configuration cannot be created",
            ))?;
        }
        fs::write(paths.config_file(), updated.to_toml()?)
            .map_err(io_error("the configuration cannot be written"))?;
    }
    let spec = spec(paths);
    let registration = hostspire_platform::install(&spec)?;
    let started = hostspire_platform::status(&spec)?.run != RunState::Running;
    if started {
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
    hostspire_platform::uninstall(NAME)?;
    for file in [
        paths.service_executable(),
        paths.staged_executable(),
        paths.previous_executable(),
        paths.installed_command(),
        paths.update_state(),
    ] {
        let _ = fs::remove_file(file);
    }
    Ok(())
}

/// Starts the service now.
///
/// # Errors
///
/// [`Error::Platform`] when nothing is registered or the system refuses.
pub fn start(_paths: &Paths) -> Result<(), Error> {
    Ok(hostspire_platform::start(NAME)?)
}

/// Stops the service and keeps it stopped until [`start`].
///
/// # Errors
///
/// [`Error::Platform`] when nothing is registered or the system refuses.
pub fn stop(_paths: &Paths) -> Result<(), Error> {
    Ok(hostspire_platform::stop(NAME)?)
}

/// Stops the service and starts it again.
///
/// # Errors
///
/// As [`stop`] and [`start`].
pub fn restart(_paths: &Paths) -> Result<(), Error> {
    Ok(hostspire_platform::restart(NAME)?)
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
