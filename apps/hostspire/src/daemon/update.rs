//! Updates: the service runs its own copy, notices a newer installed command, swaps it in by
//! renaming and goes back when the new copy does not start.
//!
//! The registered program is a copy of the daemon in the data folder, so the installed command is
//! never in use and a package manager can replace it at any time. The files here never download
//! or replace an executable on their own: the only route to a new version is the installed
//! command, which a person or `cargo binstall` replaces.
//!
//! # Which copy is which
//!
//! The copy that runs is `hostspired`, and `hostspired-previous` is always the last copy that was
//! confirmed as working, which is what a failed update goes back to. A copy is confirmed when
//! every essential job has worked once ([`Updater::confirm`]); until then it is on trial, and the
//! state says so (`pending`). Nothing replaces a copy that is on trial: neither the updater nor
//! `service install` ([`place_copy`]) puts anything over it or over the previous one, so that the
//! previous copy never becomes one that was not confirmed.
//!
//! A copy on trial has two starts to reach `running`, and every start counts, however early it
//! ends and whatever the code: the start is counted before anything that can fail
//! ([`Updater::starting`]). The start after those two puts the previous copy back. A copy that
//! meets a failure that another start would not cure puts the previous one back at once
//! ([`Updater::roll_back`]). Either way the version that failed is not tried again.
//!
//! # The installed command
//!
//! The installed command is run to ask its version and copied into the data folder, so it is only
//! followed when nobody but the user can have changed it: its path is absolute and inside the
//! user's home folder, and on Linux neither the file nor any folder from the home down
//! to it can be written by the group or by others and all belong to the user. When it does not
//! meet this the service does not run it, says so once in the log, and keeps the reason in the
//! state for `hostspire status` to show ([`attention`]). Windows has no such mode bits, so there
//! only the first two rules apply and the access rights that the profile folder gives are trusted.
//!
//! # The database
//!
//! Version 0.1.0 has no migration, so going back to the previous copy finds the database as that
//! copy left it. The first release that changes the schema must keep a copy of the database before
//! its new copy migrates it, and its return to the previous copy must put that copy back: the
//! previous copy ends with [`Exit::Storage`](crate::exit::Exit::Storage) when it meets a schema
//! newer than its own, and the service would stay down.
//!
//! What is remembered between runs is one small JSON file in the data folder, replaced as a whole
//! by renaming a new file over the old one, under a lock that makes one process at a time change
//! it: the service, the command line and a second instance that is leaving all write it.

use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, UNIX_EPOCH};

use hostspire_platform::{ServiceError, replace_executable, restore_executable};
use semver::Version;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::model::{Event, EventKind, Severity};
use crate::paths::{Paths, create_private_dir, replace_private};

/// How many starts a new copy gets to reach `running`; the start after them puts the previous
/// copy back.
const MAX_STARTS: u32 = 2;

/// The longest the installed command may take to say its version.
const PROBE_LIMIT: Duration = Duration::from_secs(10);

/// The longest a lookup of the newest release may take.
const LOOKUP_LIMIT: Duration = Duration::from_secs(60);

/// The longest an installation may take.
const INSTALL_LIMIT: Duration = Duration::from_secs(15 * 60);

/// How often a release is looked for and installed.
const DAY: time::Duration = time::Duration::days(1);

/// The name of the package on crates.io.
const PACKAGE: &str = "hostspire";

/// What the previous copy is called when the copy that was replaced never said its version.
const UNKNOWN_PREVIOUS: &str = "the previous copy";

/// What keeps a child process from opening a console window on Windows.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Why an update step failed. Every message says what failed and what to do.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// The state of the updater cannot be written.
    #[error("the update state could not be written: {0}; check that the data folder is writable")]
    State(#[source] io::Error),
    /// A program that the update needs did not do what was asked.
    #[error("{what}: {detail}")]
    Command {
        /// What was being done.
        what: &'static str,
        /// What went wrong.
        detail: String,
    },
    /// A program said something that is not a version.
    #[error(
        "`{0}` is not a version; the installed hostspire does not answer `--version` as expected, so reinstall it"
    )]
    NotAVersion(String),
    /// A file could not be copied.
    #[error("{what}: {source}; check that the data folder is writable and has room")]
    Copy {
        /// What was being copied.
        what: &'static str,
        /// The cause.
        source: io::Error,
    },
    /// The executable could not be replaced or restored.
    #[error(transparent)]
    Replace(#[from] ServiceError),
}

fn command_error(what: &'static str, detail: impl std::fmt::Display) -> UpdateError {
    UpdateError::Command {
        what,
        detail: detail.to_string(),
    }
}

/// A swap that was made and has not yet reached `running`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Swap {
    from: String,
    to: String,
    /// How many starts of the new copy have begun.
    starts: u32,
}

/// A return to the previous copy that the history does not know yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Returned {
    failed: String,
    restored: String,
}

/// What the installed command looked like when it was last looked at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Seen {
    length: u64,
    modified_ms: u64,
}

impl Seen {
    fn of(metadata: &fs::Metadata) -> Seen {
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |since| {
                u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
            });
        Seen {
            length: metadata.len(),
            modified_ms: modified,
        }
    }
}

/// Everything the updater remembers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// The swap that has not reached `running` yet: the copy that runs is on trial.
    pending: Option<Swap>,
    /// The version that last reached `running`, which is what the previous copy holds after the
    /// next swap.
    confirmed: Option<String>,
    /// A version that failed to start and is not tried again.
    skipped: Option<String>,
    /// The installed command as it was when last looked at.
    seen: Option<Seen>,
    #[serde(with = "time::serde::rfc3339::option")]
    last_lookup: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    last_install: Option<OffsetDateTime>,
    /// The newest stable release found, when it is newer than the running one.
    available: Option<String>,
    /// A return to the previous copy that was made and is not in the history yet.
    returned: Option<Returned>,
    /// Why the installed command is not followed, when it is not.
    refused: Option<String>,
}

fn load_state(paths: &Paths) -> State {
    match fs::read(paths.update_state()) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            tracing::warn!("the update state was damaged and was started again");
            State::default()
        }),
        Err(_) => State::default(),
    }
}

/// Runs `work` while this process holds the lock of the update state, so that the service, the
/// command line and a second instance never change it in turn from the same starting point.
fn locked<R>(
    paths: &Paths,
    work: impl FnOnce() -> Result<R, UpdateError>,
) -> Result<R, UpdateError> {
    create_private_dir(paths.data_dir()).map_err(UpdateError::State)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.update_lock())
        .map_err(UpdateError::State)?;
    file.lock().map_err(UpdateError::State)?;
    // Closing the file releases the lock, whatever way `work` ends.
    work()
}

/// Changes the state under the lock and writes it when the change made a difference.
fn edit<R>(
    paths: &Paths,
    change: impl FnOnce(&mut State) -> Result<R, UpdateError>,
) -> Result<R, UpdateError> {
    locked(paths, || {
        let mut state = load_state(paths);
        let before = state.clone();
        let result = change(&mut state)?;
        if state != before {
            save(paths, &state)?;
        }
        Ok(result)
    })
}

fn save(paths: &Paths, state: &State) -> Result<(), UpdateError> {
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|error| UpdateError::State(io::Error::other(error)))?;
    replace_private(&paths.update_state(), &bytes).map_err(UpdateError::State)
}

/// The newest stable release that the last lookup found and that is newer than this version, for
/// `hostspire status` to report. It never looks anything up.
#[must_use]
pub fn available(paths: &Paths) -> Option<String> {
    let running = Version::parse(super::VERSION).ok()?;
    let state = load_state(paths);
    let latest = Version::parse(state.available.as_deref()?).ok()?;
    (latest > running).then(|| latest.to_string())
}

/// Why the service does not follow the installed command, when it does not, for
/// `hostspire status` to report. The text names no path.
#[must_use]
pub fn attention(paths: &Paths) -> Option<String> {
    load_state(paths).refused
}

/// Whether this process is the copy that the service registers, which is the only one that
/// updates itself.
#[must_use]
pub fn is_registered_copy(paths: &Paths) -> bool {
    let running = std::env::current_exe().and_then(fs::canonicalize);
    let registered = fs::canonicalize(paths.service_executable());
    matches!((running, registered), (Ok(running), Ok(registered)) if running == registered)
}

/// Remembers which installed command to watch.
///
/// # Errors
///
/// The error of the file system when the file cannot be written.
pub fn write_installed_command(paths: &Paths, installed: &Path) -> io::Result<()> {
    replace_private(
        &paths.installed_command(),
        installed.to_string_lossy().as_bytes(),
    )
}

fn installed_command(paths: &Paths) -> Option<PathBuf> {
    let text = fs::read_to_string(paths.installed_command()).ok()?;
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| PathBuf::from(line))
}

/// Why an installed command is not followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    NotAbsolute,
    NoHome,
    Outside,
    OpenToOthers,
}

impl Refusal {
    /// What to tell the person: what is wrong and what to do, without a path.
    fn text(self) -> &'static str {
        match self {
            Refusal::NotAbsolute => {
                "the installed command is not an absolute path, so it is not run; reinstall hostspire"
            }
            Refusal::NoHome => {
                "the home folder of the user is unknown, so the installed command is not run; set the HOME variable"
            }
            Refusal::Outside => {
                "the installed command is outside the home folder of the user, so it is not run; install hostspire with cargo for this user"
            }
            Refusal::OpenToOthers => {
                "the installed command, or a folder above it in the home folder, can be changed by other users, so it is not run; remove their write access"
            }
        }
    }
}

/// The installed command at `raw` as the file it is, when the service may run it: `Ok(None)` when
/// there is no such file, and the reason when it is not to be trusted. `home` is the home folder
/// of the user.
fn trusted_command(raw: &Path, home: Option<&Path>) -> Result<Option<PathBuf>, Refusal> {
    if !raw.is_absolute() {
        return Err(Refusal::NotAbsolute);
    }
    let Some(home) = home.and_then(|home| fs::canonicalize(home).ok()) else {
        return Err(Refusal::NoHome);
    };
    // Symbolic links are followed first, so that what is judged is where the file really is.
    let Ok(command) = fs::canonicalize(raw) else {
        return Ok(None);
    };
    if command == home || !command.starts_with(&home) {
        return Err(Refusal::Outside);
    }
    if !closed_to_others(&command, &home) {
        return Err(Refusal::OpenToOthers);
    }
    Ok(Some(command))
}

/// Whether the file at `file` and every folder from the one it is in up to `home` belong to the
/// owner of `home` and cannot be written by anyone else. Write access of the group is fine when the
/// group is the one that many Linux systems make for each user alone, with the number of the user.
#[cfg(unix)]
fn closed_to_others(file: &Path, home: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    let Ok(owner) = fs::metadata(home).map(|metadata| metadata.uid()) else {
        return false;
    };
    let mut current = Some(file);
    while let Some(path) = current {
        let Ok(metadata) = fs::metadata(path) else {
            return false;
        };
        let others = if metadata.gid() == owner {
            0o002
        } else {
            0o022
        };
        if metadata.uid() != owner || metadata.mode() & others != 0 {
            return false;
        }
        if path == home {
            return true;
        }
        current = path.parent();
    }
    // The top was reached without meeting the home folder.
    false
}

/// Windows decides who may write a file by access rights that the profile folder hands down, and
/// those are the user's own.
#[cfg(not(unix))]
fn closed_to_others(_file: &Path, _home: &Path) -> bool {
    true
}

/// How a copy of the daemon says its version.
pub trait Probe: Send + Sync {
    /// The version that `executable` reports.
    ///
    /// # Errors
    ///
    /// [`UpdateError::Command`] when it does not run or does not answer in time, and
    /// [`UpdateError::NotAVersion`] when its answer is not a version.
    fn version_of(&self, executable: &Path) -> Result<Version, UpdateError>;
}

/// Runs the executable with `--version`, which is how hostspire and hostspired report theirs.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunVersion;

impl Probe for RunVersion {
    fn version_of(&self, executable: &Path) -> Result<Version, UpdateError> {
        let mut command = std::process::Command::new(executable);
        command
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command
            .spawn()
            .map_err(|error| command_error("the executable could not be started", error))?;
        let deadline = Instant::now() + PROBE_LIMIT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(command_error(
                        "the executable did not answer in time",
                        "it was ended",
                    ));
                }
                Err(error) => {
                    return Err(command_error("the executable cannot be waited for", error));
                }
            }
        };
        if !status.success() {
            return Err(command_error(
                "the executable failed when asked for its version",
                status,
            ));
        }
        let mut text = String::new();
        if let Some(mut output) = child.stdout.take() {
            output
                .read_to_string(&mut text)
                .map_err(|error| command_error("the answer cannot be read", error))?;
        }
        let word = text
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().last())
            .unwrap_or_default();
        Version::parse(word).map_err(|_| UpdateError::NotAVersion(word.chars().take(40).collect()))
    }
}

/// How the daemon started with respect to an update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// No update is under way.
    Normal,
    /// This is a new copy that has not yet reached `running`; `attempt` is the number of its start.
    Trial {
        /// 1 for the first start of the new copy, 2 for the second.
        attempt: u32,
    },
    /// The new copy did not reach `running` in its starts, or met a failure that another start
    /// would not cure, so the previous copy was put back. The caller must restart the service to
    /// run it.
    RolledBack {
        /// The version that failed; it is skipped from now on.
        failed: String,
        /// The version that is back.
        restored: String,
    },
}

/// A new copy that was put in place and must be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Swapped {
    /// The version that ran.
    pub from: String,
    /// The version that runs next.
    pub to: String,
}

/// What to do about releases right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Whether it is time to look for the newest release.
    pub lookup: bool,
    /// The release to install now, when that is allowed.
    pub install: Option<Version>,
}

/// The updater of one running copy of the daemon.
#[derive(Debug, Clone)]
pub struct Updater {
    paths: Paths,
    running: Version,
    cargo_home: Option<PathBuf>,
    home: Option<PathBuf>,
}

impl Updater {
    /// An updater for the daemon that runs as version `running`.
    ///
    /// # Errors
    ///
    /// [`UpdateError::NotAVersion`] when `running` is not a version.
    pub fn new(paths: &Paths, running: &str) -> Result<Updater, UpdateError> {
        let running = Version::parse(running)
            .map_err(|_| UpdateError::NotAVersion(running.chars().take(40).collect()))?;
        Ok(Updater {
            paths: paths.clone(),
            running,
            cargo_home: cargo_home(),
            home: std::env::home_dir(),
        })
    }

    /// Looks for what `cargo` installed in `home` instead of in `CARGO_HOME` or `~/.cargo`, which
    /// is where the installed command must be for the updater to install releases.
    #[must_use]
    pub fn with_cargo_home(mut self, home: impl Into<PathBuf>) -> Updater {
        self.cargo_home = Some(home.into());
        self
    }

    /// Takes `home` as the home folder of the user, inside which the installed command must be,
    /// instead of the one the system names.
    #[must_use]
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Updater {
        self.home = Some(home.into());
        self
    }

    /// The version that runs.
    #[must_use]
    pub fn running(&self) -> &Version {
        &self.running
    }

    /// Notes that the daemon starts, and puts the previous copy back when the new one has not
    /// reached `running` in its starts. It is the first thing the service does after taking the
    /// instance lock, so that a start that fails at any later point still counts.
    ///
    /// # Errors
    ///
    /// [`UpdateError::Replace`] when the previous copy cannot be put back, in which case nothing
    /// is recorded and the next start tries again, and [`UpdateError::State`] when the state
    /// cannot be written.
    pub fn starting(&self) -> Result<Start, UpdateError> {
        edit(&self.paths, |state| {
            let Some(swap) = state.pending.clone() else {
                return Ok(Start::Normal);
            };
            if swap.to != self.running.to_string() {
                // Another copy is running than the one that was swapped in: the swap was undone or
                // overtaken, so there is nothing to watch.
                state.pending = None;
                return Ok(Start::Normal);
            }
            if swap.starts >= MAX_STARTS {
                return self.undo(state, swap);
            }
            let attempt = swap.starts + 1;
            state.pending = Some(Swap {
                starts: attempt,
                ..swap
            });
            Ok(Start::Trial { attempt })
        })
    }

    /// Puts the previous copy back at once when this copy is on trial, because it met a failure
    /// that another start would not cure, such as a configuration it cannot read or storage it
    /// cannot use. [`Start::Normal`] when this copy is not on trial.
    ///
    /// # Errors
    ///
    /// As [`Updater::starting`].
    pub fn roll_back(&self) -> Result<Start, UpdateError> {
        edit(&self.paths, |state| match state.pending.clone() {
            Some(swap) if swap.to == self.running.to_string() => self.undo(state, swap),
            _ => Ok(Start::Normal),
        })
    }

    /// Takes back the count of this start, because it ended for a fault of the machine that says
    /// nothing about this copy: the system may start the service again and again while the fault
    /// lasts, and that must not use up the trial. Nothing to do when this copy is not on trial.
    ///
    /// # Errors
    ///
    /// [`UpdateError::State`] when the state cannot be written.
    pub fn uncount(&self) -> Result<(), UpdateError> {
        edit(&self.paths, |state| {
            if let Some(swap) = &mut state.pending
                && swap.to == self.running.to_string()
            {
                swap.starts = swap.starts.saturating_sub(1);
            }
            Ok(())
        })
    }

    /// Puts the previous copy in place of this one and remembers why.
    fn undo(&self, state: &mut State, swap: Swap) -> Result<Start, UpdateError> {
        restore_executable(
            &self.paths.service_executable(),
            &self.paths.previous_executable(),
        )?;
        state.pending = None;
        state.skipped = Some(swap.to.clone());
        state.returned = Some(Returned {
            failed: swap.to.clone(),
            restored: swap.from.clone(),
        });
        Ok(Start::RolledBack {
            failed: swap.to,
            restored: swap.from,
        })
    }

    /// Notes that the daemon reached `running`, which ends the trial of a new copy and makes this
    /// the copy that the next update keeps as the previous one. Returns whether there was a
    /// trial.
    ///
    /// # Errors
    ///
    /// [`UpdateError::State`] when the state cannot be written.
    pub fn confirm(&self) -> Result<bool, UpdateError> {
        let running = self.running.to_string();
        edit(&self.paths, |state| {
            let trial = state.pending.take().is_some();
            state.confirmed = Some(running);
            Ok(trial)
        })
    }

    /// The failed and the restored version of a return to the previous copy that this copy was
    /// put back by and that the history does not hold yet, to record as an event.
    #[must_use]
    pub fn unreported_return(&self) -> Option<(String, String)> {
        load_state(&self.paths)
            .returned
            .map(|returned| (returned.failed, returned.restored))
    }

    /// Notes that the return to the previous copy is in the history.
    ///
    /// # Errors
    ///
    /// [`UpdateError::State`] when the state cannot be written.
    pub fn return_reported(&self) -> Result<(), UpdateError> {
        edit(&self.paths, |state| {
            state.returned = None;
            Ok(())
        })
    }

    /// Looks at the installed command. When it is one to follow, changed and reports a higher
    /// version than the one that runs, checks that the copy runs from its new place, puts it in
    /// place of the running copy by renaming, keeping the running one, and says so. The caller
    /// restarts the service.
    ///
    /// A version that failed to start before is not tried again, and nothing is replaced while
    /// the running copy is not confirmed: the previous copy is the last one that was.
    ///
    /// # Errors
    ///
    /// The probe's errors when the installed command does not run, which is tried again at the
    /// next call; [`UpdateError::Copy`], [`UpdateError::Replace`] and [`UpdateError::State`] when
    /// the new copy cannot be put in place, in which case the running copy is untouched.
    pub fn check_installed(&self, probe: &dyn Probe) -> Result<Option<Swapped>, UpdateError> {
        let state = load_state(&self.paths);
        let running = self.running.to_string();
        if let Some(swap) = &state.pending {
            // A copy is in place that has not been confirmed. If it is the one that runs, nothing
            // replaces it before it works; if it is a newer one that this process does not run
            // yet, the process only has to restart onto it.
            return Ok(Version::parse(&swap.to)
                .ok()
                .filter(|to| *to > self.running)
                .map(|to| Swapped {
                    from: running,
                    to: to.to_string(),
                }));
        }
        let Some(raw) = installed_command(&self.paths) else {
            return Ok(None);
        };
        let installed = match trusted_command(&raw, self.home.as_deref()) {
            Ok(Some(installed)) => {
                self.note_refusal(&state, None)?;
                installed
            }
            Ok(None) => return Ok(None),
            Err(refusal) => {
                self.note_refusal(&state, Some(refusal))?;
                return Ok(None);
            }
        };
        let Ok(metadata) = fs::metadata(&installed) else {
            return Ok(None);
        };
        let seen = Seen::of(&metadata);
        if state.seen.as_ref() == Some(&seen) {
            return Ok(None);
        }
        let found = probe.version_of(&installed)?;
        let skipped = state.skipped.as_deref() == Some(found.to_string().as_str());
        if found <= self.running || skipped {
            edit(&self.paths, |state| {
                state.seen = Some(seen);
                Ok(())
            })?;
            return Ok(None);
        }
        if state.confirmed.as_deref() != Some(running.as_str()) {
            // The previous copy would become one that never worked. The next call tries again.
            return Ok(None);
        }
        // The copy that will run is the one that was checked, from the place it will run from.
        let staged = self.paths.staged_executable();
        create_private_dir(&self.paths.bin_dir()).map_err(|source| UpdateError::Copy {
            what: "the folder of the service's copies cannot be created",
            source,
        })?;
        fs::copy(&installed, &staged).map_err(|source| UpdateError::Copy {
            what: "the new version cannot be copied",
            source,
        })?;
        let staged_version = probe.version_of(&staged)?;
        if staged_version != found {
            let _ = fs::remove_file(&staged);
            return Err(command_error(
                "the copy of the new version does not report the version it was copied from",
                "it was not used",
            ));
        }
        // The trial is written before the copy is put in place, so that a process that ends in
        // between leaves a state that the next start reads as a swap that did not happen.
        let swap = Swap {
            from: running.clone(),
            to: found.to_string(),
            starts: 0,
        };
        edit(&self.paths, |state| {
            state.pending = Some(swap.clone());
            Ok(())
        })?;
        if let Err(error) = replace_executable(
            &self.paths.service_executable(),
            &staged,
            &self.paths.previous_executable(),
        ) {
            let _ = edit(&self.paths, |state| {
                state.pending = None;
                Ok(())
            });
            return Err(error.into());
        }
        edit(&self.paths, |state| {
            state.seen = Some(seen);
            Ok(())
        })?;
        Ok(Some(Swapped {
            from: running,
            to: found.to_string(),
        }))
    }

    /// Remembers why the installed command is not followed, or that it is again, and says so in
    /// the log when that changes.
    fn note_refusal(&self, state: &State, refusal: Option<Refusal>) -> Result<(), UpdateError> {
        let text = refusal.map(Refusal::text);
        if state.refused.as_deref() == text {
            return Ok(());
        }
        match text {
            Some(text) => tracing::warn!("{text}"),
            None => tracing::info!("the installed command is followed again"),
        }
        edit(&self.paths, |state| {
            state.refused = text.map(str::to_owned);
            Ok(())
        })
    }

    /// What to do about releases at `now`: look for the newest when a day has passed since the
    /// last time, and, when `auto` and nothing heavy runs (`busy` is false), install the one that
    /// was found once a day, if hostspire was installed with `cargo`.
    #[must_use]
    pub fn plan(&self, now: OffsetDateTime, auto: bool, busy: bool) -> Plan {
        let state = load_state(&self.paths);
        let due = |at: Option<OffsetDateTime>| at.is_none_or(|at| (now - at).abs() >= DAY);
        // The release comes first: cargo's record is only read when there is one to install.
        let install = if auto && !busy && due(state.last_install) {
            self.wanted(&state).filter(|_| self.installed_with_cargo())
        } else {
            None
        };
        Plan {
            lookup: due(state.last_lookup),
            install,
        }
    }

    /// The release that was found and is worth installing: stable, newer than the running one and
    /// not one that failed to start.
    fn wanted(&self, state: &State) -> Option<Version> {
        let available = Version::parse(state.available.as_deref()?).ok()?;
        let skipped = state.skipped.as_deref() == Some(available.to_string().as_str());
        (available > self.running && available.pre.is_empty() && !skipped).then_some(available)
    }

    /// Whether the installed command is one to follow, was put where `cargo` puts commands and
    /// cargo's record of what it installed names hostspire, which is what `cargo install` and
    /// `cargo binstall` both leave.
    fn installed_with_cargo(&self) -> bool {
        let (Some(home), Some(raw)) = (self.cargo_home.as_deref(), installed_command(&self.paths))
        else {
            return false;
        };
        let Ok(Some(installed)) = trusted_command(&raw, self.home.as_deref()) else {
            return false;
        };
        let in_cargo_bin = installed
            .parent()
            .is_some_and(|folder| same_folder(folder, &home.join("bin")));
        in_cargo_bin
            && [".crates2.json", ".crates.toml"].iter().any(|name| {
                fs::read_to_string(home.join(name))
                    .is_ok_and(|text| text.contains(&format!("\"{PACKAGE} ")))
            })
    }

    /// Remembers that a lookup was made at `now`, and the newest stable release it found. `None`
    /// means that it found none or could not look, which keeps what was known before.
    ///
    /// # Errors
    ///
    /// [`UpdateError::State`] when the state cannot be written.
    pub fn record_lookup(
        &self,
        now: OffsetDateTime,
        latest: Option<&Version>,
    ) -> Result<(), UpdateError> {
        edit(&self.paths, |state| {
            state.last_lookup = Some(now);
            if let Some(latest) = latest {
                state.available = (*latest > self.running).then(|| latest.to_string());
            }
            Ok(())
        })
    }

    /// Remembers that an installation was started at `now`, so that it is not tried again before a
    /// day has passed, whatever its result.
    ///
    /// # Errors
    ///
    /// [`UpdateError::State`] when the state cannot be written.
    pub fn record_install(&self, now: OffsetDateTime) -> Result<(), UpdateError> {
        edit(&self.paths, |state| {
            state.last_install = Some(now);
            Ok(())
        })
    }
}

/// What `service install` did with the service's copy of the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placed {
    /// There was no copy, and now there is.
    Created,
    /// The copy is the same file already.
    Unchanged,
    /// The copy was replaced, the one that ran was kept as the previous one and the new one is on
    /// trial.
    Replaced,
    /// A copy is on trial, and nothing is put over it or over the previous one. The installed
    /// command is followed once the copy on trial works.
    Deferred,
}

/// Puts a copy of `installed`, which is `version` of the daemon, where the service runs it from,
/// under the lock of the update state. A running copy is replaced by renaming and kept as the
/// previous one, and the new one is on trial; a copy that is on trial is left as it is, because
/// the previous copy is the last one that worked.
///
/// # Errors
///
/// [`UpdateError::Copy`] when a file cannot be read, made or put in place,
/// [`UpdateError::Replace`] when the system refuses the replacement and [`UpdateError::State`]
/// when the state cannot be written.
pub fn place_copy(paths: &Paths, installed: &Path, version: &str) -> Result<Placed, UpdateError> {
    locked(paths, || {
        let target = paths.service_executable();
        create_private_dir(&paths.bin_dir()).map_err(|source| UpdateError::Copy {
            what: "the folder of the service's copy cannot be created",
            source,
        })?;
        let existing = fs::read(&target).ok();
        let wanted = fs::read(installed).map_err(|source| UpdateError::Copy {
            what: "the daemon executable cannot be read",
            source,
        })?;
        if existing.as_deref() == Some(wanted.as_slice()) {
            return Ok(Placed::Unchanged);
        }
        let state = load_state(paths);
        if existing.is_some() && state.pending.is_some() {
            return Ok(Placed::Deferred);
        }
        let staged = paths.staged_executable();
        fs::copy(installed, &staged).map_err(|source| UpdateError::Copy {
            what: "the daemon executable cannot be copied",
            source,
        })?;
        if existing.is_none() {
            fs::rename(&staged, &target).map_err(|source| UpdateError::Copy {
                what: "the daemon executable cannot be put in place",
                source,
            })?;
            return Ok(Placed::Created);
        }
        // The copy that is replaced is not on trial, so it is the one that worked.
        let mut trial = state.clone();
        trial.pending = Some(Swap {
            from: state
                .confirmed
                .clone()
                .unwrap_or_else(|| UNKNOWN_PREVIOUS.to_owned()),
            to: version.to_owned(),
            starts: 0,
        });
        save(paths, &trial)?;
        if let Err(error) = replace_executable(&target, &staged, &paths.previous_executable()) {
            let _ = save(paths, &state);
            return Err(error.into());
        }
        Ok(Placed::Replaced)
    })
}

/// The home of cargo: `CARGO_HOME` when it names an absolute path, `~/.cargo` otherwise.
fn cargo_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".cargo")))
}

/// Whether two folders are the same one.
fn same_folder(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// The `cargo` to run: the one next to the installed commands when there is one.
#[must_use]
pub fn cargo_program() -> PathBuf {
    let name = format!("cargo{}", std::env::consts::EXE_SUFFIX);
    cargo_home()
        .map(|home| home.join("bin").join(&name))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

/// The newest stable release of hostspire on crates.io. `cargo info` is asked for the major version
/// that runs, because without one it names the newest version of all, which is a pre-release while
/// the next release is in development. It still names that one beside its answer, so the first
/// release of the next major version is found too. The command is ended when this future is
/// dropped.
///
/// # Errors
///
/// [`UpdateError::Command`] when cargo cannot be run, does not answer in time or fails.
pub async fn latest_release(
    cargo: &Path,
    running: &Version,
) -> Result<Option<Version>, UpdateError> {
    let mut command = tokio::process::Command::new(cargo);
    command
        .args(["info", "--color", "never", "--registry", "crates-io"])
        .arg(format!("{PACKAGE}@{}", running.major))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let output = tokio::time::timeout(LOOKUP_LIMIT, command.output())
        .await
        .map_err(|_| command_error("cargo did not answer in time", "the lookup was ended"))?
        .map_err(|error| command_error("cargo could not be run", error))?;
    if !output.status.success() {
        return Err(command_error(
            "cargo could not look for the newest release",
            output.status,
        ));
    }
    Ok(newest_stable(&String::from_utf8_lossy(&output.stdout)))
}

/// The newest stable version on the line of `cargo info` that says the version, such as
/// `version: 1.3.0 (latest 2.0.0-rc.3)`.
fn newest_stable(info: &str) -> Option<Version> {
    info.lines()
        .find_map(|line| line.strip_prefix("version: "))?
        .split([' ', '(', ')'])
        .filter_map(|word| Version::parse(word).ok())
        .filter(|version| version.pre.is_empty())
        .max()
}

/// Installs `version` of hostspire with `cargo binstall`, the route a person uses. Only the
/// archives that the project's own manifest names are used, and nothing is compiled. The command
/// is ended when this future is dropped.
///
/// # Errors
///
/// [`UpdateError::Command`] when cargo cannot be run, does not finish in time or fails.
pub async fn install_release(cargo: &Path, version: &Version) -> Result<(), UpdateError> {
    let mut command = tokio::process::Command::new(cargo);
    command
        .args([
            "binstall",
            "--no-confirm",
            "--disable-strategies",
            "quick-install,compile",
            "--version",
        ])
        .arg(version.to_string())
        .arg(PACKAGE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let status = tokio::time::timeout(INSTALL_LIMIT, command.status())
        .await
        .map_err(|_| command_error("the installation took too long", "it was ended"))?
        .map_err(|error| command_error("cargo binstall could not be run", error))?;
    if status.success() {
        Ok(())
    } else {
        Err(command_error(
            "cargo binstall could not install the new version",
            status,
        ))
    }
}

/// The event that records an update, with both versions, so that a change in the readings can be
/// traced to it.
#[must_use]
pub fn updated_event(from: &str, to: &str, at: OffsetDateTime) -> Event {
    Event {
        key: format!("hostspire-update-{from}-{to}"),
        at,
        kind: EventKind::Change,
        severity: Severity::Info,
        source: "hostspire".to_owned(),
        summary: format!("hostspire was updated from {from} to {to}."),
        executable: None,
        session: None,
    }
}

/// The event that records a return to the previous copy, with both versions.
#[must_use]
pub fn rolled_back_event(failed: &str, restored: &str, at: OffsetDateTime) -> Event {
    Event {
        key: format!("hostspire-rollback-{failed}-{restored}"),
        at,
        kind: EventKind::Change,
        severity: Severity::Warning,
        source: "hostspire".to_owned(),
        summary: format!(
            "hostspire {failed} did not start, so hostspire went back from {failed} to {restored} and will not try {failed} again."
        ),
        executable: None,
        session: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: a stable release hidden by the pre-release that follows it, so that a machine
    // that updates itself never does while the next version is in development.
    #[test]
    fn the_newest_stable_release_is_found_beside_a_newer_pre_release() {
        for (line, newest) in [
            ("version: 0.7.10 (latest 0.8.0-dev.4)", Some("0.7.10")),
            ("version: 0.7.10 (latest 1.0.0)", Some("1.0.0")),
            ("version: 0.7.10", Some("0.7.10")),
            ("version: 0.8.0-dev.4", None),
        ] {
            let info = format!("hostspire #telemetry\nHost telemetry\n{line}\nlicense: MIT\n");
            let found = newest_stable(&info).map(|version| version.to_string());
            assert_eq!(found.as_deref(), newest, "{line}");
        }
    }
}
