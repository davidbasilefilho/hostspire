//! Updates: the service runs its own copy, notices a newer installed command, swaps it in by
//! renaming and goes back when the new copy does not start.
//!
//! The registered program is a copy of the daemon in the data folder, so the installed command is
//! never in use and a package manager can replace it at any time. The files here never download
//! or replace an executable on their own: the only route to a new version is the installed
//! command, which a person or `cargo binstall` replaces.
//!
//! What is remembered between runs is one small JSON file in the data folder, written by renaming
//! a new file over the old one, so that a power cut leaves the old state or the new one.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, UNIX_EPOCH};

use hostspire_platform::{ServiceError, replace_executable, restore_executable};
use semver::Version;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::model::{Event, EventKind, Severity};
use crate::paths::Paths;

/// How many starts a new copy gets to reach `running` before the previous one comes back.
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
    /// The swap that has not reached `running` yet.
    pending: Option<Swap>,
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

/// The newest stable release that the last lookup found and that is newer than this version, for
/// `hostspire status` to report. It never looks anything up.
#[must_use]
pub fn available(paths: &Paths) -> Option<String> {
    let running = Version::parse(super::VERSION).ok()?;
    let state = load_state(paths);
    let latest = Version::parse(state.available.as_deref()?).ok()?;
    (latest > running).then(|| latest.to_string())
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
    fs::write(
        paths.installed_command(),
        installed.to_string_lossy().as_bytes(),
    )
}

fn installed_command(paths: &Paths) -> Option<PathBuf> {
    let text = fs::read_to_string(paths.installed_command()).ok()?;
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| PathBuf::from(line))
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
    /// The new copy did not reach `running` in its starts, so the previous copy was put back. The
    /// caller must restart the service to run it.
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
        })
    }

    /// Looks for what `cargo` installed in `home` instead of in `CARGO_HOME` or `~/.cargo`, which
    /// is where the installed command must be for the updater to install releases.
    #[must_use]
    pub fn with_cargo_home(mut self, home: impl Into<PathBuf>) -> Updater {
        self.cargo_home = Some(home.into());
        self
    }

    /// The version that runs.
    #[must_use]
    pub fn running(&self) -> &Version {
        &self.running
    }

    fn save(&self, state: &State) -> Result<(), UpdateError> {
        let path = self.paths.update_state();
        let temporary = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(state)
            .map_err(|error| UpdateError::State(io::Error::other(error)))?;
        fs::write(&temporary, bytes).map_err(UpdateError::State)?;
        fs::rename(&temporary, &path).map_err(UpdateError::State)
    }

    /// Notes that the daemon starts, and puts the previous copy back when the new one has not
    /// reached `running` in its starts.
    ///
    /// # Errors
    ///
    /// [`UpdateError::Replace`] when the previous copy cannot be put back, in which case nothing
    /// is recorded and the next start tries again, and [`UpdateError::State`] when the state
    /// cannot be written.
    pub fn starting(&self) -> Result<Start, UpdateError> {
        let mut state = load_state(&self.paths);
        let Some(swap) = state.pending.clone() else {
            return Ok(Start::Normal);
        };
        if swap.to != self.running.to_string() {
            // Another copy is running than the one that was swapped in: the swap was undone or
            // overtaken, so there is nothing to watch.
            state.pending = None;
            self.save(&state)?;
            return Ok(Start::Normal);
        }
        if swap.starts >= MAX_STARTS {
            restore_executable(
                &self.paths.service_executable(),
                &self.paths.previous_executable(),
            )?;
            state.pending = None;
            state.skipped = Some(swap.to.clone());
            self.save(&state)?;
            return Ok(Start::RolledBack {
                failed: swap.to,
                restored: swap.from,
            });
        }
        let attempt = swap.starts + 1;
        state.pending = Some(Swap {
            starts: attempt,
            ..swap
        });
        self.save(&state)?;
        Ok(Start::Trial { attempt })
    }

    /// Notes that the daemon reached `running`, which ends the trial of a new copy. Returns whether
    /// there was one.
    ///
    /// # Errors
    ///
    /// [`UpdateError::State`] when the state cannot be written.
    pub fn confirm(&self) -> Result<bool, UpdateError> {
        let mut state = load_state(&self.paths);
        if state.pending.take().is_none() {
            return Ok(false);
        }
        self.save(&state)?;
        Ok(true)
    }

    /// Looks at the installed command. When it changed and reports a higher version than the one
    /// that runs, checks that the copy runs from its new place, puts it in place of the running
    /// copy by renaming, keeping the running one, and says so. The caller restarts the service.
    ///
    /// A version that failed to start before is not tried again.
    ///
    /// # Errors
    ///
    /// The probe's errors when the installed command does not run, which is tried again at the
    /// next call; [`UpdateError::Copy`], [`UpdateError::Replace`] and [`UpdateError::State`] when
    /// the new copy cannot be put in place, in which case the running copy is untouched.
    pub fn check_installed(&self, probe: &dyn Probe) -> Result<Option<Swapped>, UpdateError> {
        let Some(installed) = installed_command(&self.paths) else {
            return Ok(None);
        };
        let Ok(metadata) = fs::metadata(&installed) else {
            return Ok(None);
        };
        let seen = Seen::of(&metadata);
        let mut state = load_state(&self.paths);
        if state.seen.as_ref() == Some(&seen) {
            return Ok(None);
        }
        let found = probe.version_of(&installed)?;
        let skipped = state.skipped.as_deref() == Some(found.to_string().as_str());
        if found <= self.running || skipped {
            state.seen = Some(seen);
            self.save(&state)?;
            return Ok(None);
        }
        // The copy that will run is the one that was checked, from the place it will run from.
        let staged = self.paths.staged_executable();
        fs::create_dir_all(self.paths.bin_dir()).map_err(|source| UpdateError::Copy {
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
        replace_executable(
            &self.paths.service_executable(),
            &staged,
            &self.paths.previous_executable(),
        )?;
        state.pending = Some(Swap {
            from: self.running.to_string(),
            to: found.to_string(),
            starts: 0,
        });
        state.seen = Some(seen);
        self.save(&state)?;
        Ok(Some(Swapped {
            from: self.running.to_string(),
            to: found.to_string(),
        }))
    }

    /// What to do about releases at `now`: look for the newest when a day has passed since the
    /// last time, and, when `auto` and nothing heavy runs (`busy` is false), install the one that
    /// was found once a day, if hostspire was installed with `cargo`.
    #[must_use]
    pub fn plan(&self, now: OffsetDateTime, auto: bool, busy: bool) -> Plan {
        let state = load_state(&self.paths);
        let due = |at: Option<OffsetDateTime>| at.is_none_or(|at| (now - at).abs() >= DAY);
        let install = if auto
            && !busy
            && due(state.last_install)
            && installed_with_cargo(&self.paths, self.cargo_home.as_deref())
        {
            self.wanted(&state)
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
        let mut state = load_state(&self.paths);
        state.last_lookup = Some(now);
        if let Some(latest) = latest {
            state.available = (*latest > self.running).then(|| latest.to_string());
        }
        self.save(&state)
    }

    /// Remembers that an installation was started at `now`, so that it is not tried again before a
    /// day has passed, whatever its result.
    ///
    /// # Errors
    ///
    /// [`UpdateError::State`] when the state cannot be written.
    pub fn record_install(&self, now: OffsetDateTime) -> Result<(), UpdateError> {
        let mut state = load_state(&self.paths);
        state.last_install = Some(now);
        self.save(&state)
    }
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

/// Whether the installed command was put where `cargo` puts commands and cargo's record of what
/// it installed names hostspire, which is what `cargo install` and `cargo binstall` both leave.
fn installed_with_cargo(paths: &Paths, home: Option<&Path>) -> bool {
    let (Some(home), Some(installed)) = (home, installed_command(paths)) else {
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

/// The `cargo` to run: the one next to the installed commands when there is one.
#[must_use]
pub fn cargo_program() -> PathBuf {
    let name = format!("cargo{}", std::env::consts::EXE_SUFFIX);
    cargo_home()
        .map(|home| home.join("bin").join(&name))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

/// The newest stable release of hostspire on crates.io, which `cargo search` reports.
///
/// # Errors
///
/// [`UpdateError::Command`] when cargo cannot be run, does not answer in time or fails.
pub async fn latest_release(cargo: &Path) -> Result<Option<Version>, UpdateError> {
    let mut command = tokio::process::Command::new(cargo);
    command
        .args(["search", PACKAGE, "--limit", "1"])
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
    let text = String::from_utf8_lossy(&output.stdout);
    let prefix = format!("{PACKAGE} = \"");
    Ok(text
        .lines()
        .find_map(|line| {
            let rest = line.strip_prefix(prefix.as_str())?;
            Version::parse(rest.split('"').next()?).ok()
        })
        .filter(|version| version.pre.is_empty()))
}

/// Installs `version` of hostspire with `cargo binstall`, the route a person uses. Only the
/// archives that the project's own manifest names are used, and nothing is compiled.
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
