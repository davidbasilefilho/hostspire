//! Where hostspire keeps its files, from one function, following the conventions of each system.
//!
//! | | Windows | Linux | macOS |
//! |---|---|---|---|
//! | data | `%LOCALAPPDATA%\hostspire` | `$XDG_DATA_HOME/hostspire` | `~/Library/Application Support/hostspire` |
//! | configuration | `%APPDATA%\hostspire\config.toml` | `$XDG_CONFIG_HOME/hostspire/config.toml` | `<data>/config.toml` |
//! | logs | `<data>\logs` | `$XDG_STATE_HOME/hostspire` | `~/Library/Logs/hostspire` |
//!
//! On Linux a variable that is unset, empty or not an absolute path gives way to its default
//! (`~/.local/share`, `~/.config`, `~/.local/state`), as the XDG specification says.
//!
//! [`Paths`] only computes names. What hostspire writes is private to the user: [`create_private_dir`]
//! makes a folder that only the user can open, and [`create_private`] and [`write_private`] make
//! files that only the user can read, on the systems whose files have such modes.

use std::env::consts::EXE_SUFFIX;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The name of the application in every folder name.
const APP: &str = "hostspire";

/// Why the folders of hostspire cannot be found.
#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    /// Neither the variables of the system nor the home folder say where to put files.
    #[error(
        "the home folder of the user cannot be found; set the HOME variable (USERPROFILE on Windows) and try again"
    )]
    NoHome,
}

/// The folders and files of one installation of hostspire.
///
/// The service, the command line and the tests all ask this type, so that a path is decided in
/// one place. Its methods touch the disk only to make the folders ([`Paths::create_private_folders`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    data: PathBuf,
    config: PathBuf,
    logs: PathBuf,
}

/// The families of systems that differ in where files go.
#[derive(Debug, Clone, Copy)]
enum System {
    Windows,
    MacOs,
    Other,
}

impl System {
    fn current() -> System {
        if cfg!(windows) {
            System::Windows
        } else if cfg!(target_os = "macos") {
            System::MacOs
        } else {
            System::Other
        }
    }
}

impl Paths {
    /// The folders of the current user on this system.
    ///
    /// # Errors
    ///
    /// [`PathsError::NoHome`] when the home folder cannot be found and the variables that name the
    /// folders are not set.
    pub fn for_user() -> Result<Paths, PathsError> {
        resolve(
            System::current(),
            |name| std::env::var_os(name),
            std::env::home_dir(),
        )
    }

    /// Folders under `root`, for tests and for running beside the real ones without touching them.
    #[must_use]
    pub fn under(root: impl AsRef<Path>) -> Paths {
        let root = root.as_ref();
        Paths {
            data: root.join("data"),
            config: root.join("config").join("config.toml"),
            logs: root.join("logs"),
        }
    }

    /// Makes the data, log and configuration folders, closed to everyone but the user, and closes
    /// those that exist already with another mode (see [`create_private_dir`]).
    ///
    /// # Errors
    ///
    /// The error of the file system for the first folder that cannot be made.
    pub fn create_private_folders(&self) -> io::Result<()> {
        create_private_dir(&self.data)?;
        create_private_dir(&self.logs)?;
        match self.config.parent() {
            Some(folder) => create_private_dir(folder),
            None => Ok(()),
        }
    }

    /// The folder of the database, the synchronisation, the service's own copy and every other
    /// file that belongs to the data.
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data
    }

    /// The configuration file. It may not exist: every key then has its default.
    #[must_use]
    pub fn config_file(&self) -> &Path {
        &self.config
    }

    /// The folder of the log files of the service.
    #[must_use]
    pub fn log_dir(&self) -> &Path {
        &self.logs
    }

    /// The SQLite database.
    #[must_use]
    pub fn database(&self) -> PathBuf {
        self.data.join("hostspire.db")
    }

    /// The folder the synchronisation owns: its repositories and its lock.
    #[must_use]
    pub fn sync_dir(&self) -> PathBuf {
        self.data.join("sync")
    }

    /// The service's own copy of the daemon executable. The installed command is never run by the
    /// service, so a package manager can replace it at any time.
    #[must_use]
    pub fn service_executable(&self) -> PathBuf {
        self.bin_dir().join(format!("hostspired{EXE_SUFFIX}"))
    }

    /// The folder of the service's own copies. Replacing an executable is a rename, so a new copy
    /// and the previous one live next to the running one.
    #[must_use]
    pub fn bin_dir(&self) -> PathBuf {
        self.data.join("bin")
    }

    /// Where a new copy waits while it is checked, before it takes the place of the running one.
    #[must_use]
    pub fn staged_executable(&self) -> PathBuf {
        self.bin_dir().join(format!("hostspired-next{EXE_SUFFIX}"))
    }

    /// The copy that ran before the last update, kept to go back to.
    #[must_use]
    pub fn previous_executable(&self) -> PathBuf {
        self.bin_dir()
            .join(format!("hostspired-previous{EXE_SUFFIX}"))
    }

    /// The file whose lock says that an instance of the service is running.
    #[must_use]
    pub fn lock_file(&self) -> PathBuf {
        self.data.join("hostspire.lock")
    }

    /// What the updater remembers between runs.
    #[must_use]
    pub fn update_state(&self) -> PathBuf {
        self.data.join("update.json")
    }

    /// The file that names the installed daemon executable, written by `service install`, whose
    /// changes the service watches to notice a new version.
    #[must_use]
    pub fn installed_command(&self) -> PathBuf {
        self.data.join("installed-command")
    }

    /// The file in which the running instance of the service writes who it is, so that a request
    /// to stop can name it. The lock file holds no text, because on Windows a locked file cannot
    /// be read by another process.
    #[must_use]
    pub fn instance_file(&self) -> PathBuf {
        self.data.join("hostspire.instance")
    }

    /// The request to stop that `service stop` and its kin leave for the running instance, which
    /// the instance notices, removes and obeys.
    #[must_use]
    pub fn stop_request(&self) -> PathBuf {
        self.data.join("stop-request")
    }

    /// The file that says that `hostspire setup` was finished here, so that a later setup knows that a
    /// missing service is what the person chose. A configuration file does not say so, because it
    /// can be written by hand before any setup.
    #[must_use]
    pub fn setup_marker(&self) -> PathBuf {
        self.data.join("setup-done")
    }

    /// The lock that makes one process at a time change the update state.
    #[must_use]
    pub fn update_lock(&self) -> PathBuf {
        self.data.join("update.lock")
    }

    /// When the service last restarted itself because a job did not answer, so that it does not
    /// do so again within the hour.
    #[must_use]
    pub fn watchdog(&self) -> PathBuf {
        self.data.join("watchdog")
    }
}

/// Makes `path`, and the folders above it that are missing, so that only the user can open the
/// last one: mode `0700` on Linux and macOS, where an existing folder with another mode is
/// corrected as far as the user owns it. Windows folders inherit the access rights of the profile
/// they are in, which only the user can enter.
///
/// # Errors
///
/// The error of the file system when the folder cannot be made.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
        let mode = fs::metadata(path)?.permissions().mode() & 0o777;
        if mode != 0o700 {
            // A folder that someone else owns cannot be corrected, and is not ours to refuse.
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

/// Creates `path`, or empties it, for writing, so that only the user can read it: mode `0600` on
/// Linux and macOS, also for a file that exists already.
///
/// # Errors
///
/// The error of the file system when the file cannot be opened.
pub fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600);
        let file = options.open(path)?;
        // `mode` applies to a file that is made, not to one that was there.
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        options.open(path)
    }
}

/// Writes `bytes` as the whole of the file at `path`, which only the user can read.
///
/// # Errors
///
/// The error of the file system when the file cannot be written.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    create_private(path)?.write_all(bytes)
}

/// Replaces the file at `path` with one that holds `bytes` and that only the user can read, so
/// that a reader, and a power cut, find the old content or the new one and never half of it. The
/// bytes are on disk before the old file goes, and the temporary file has a name of its own, so
/// that two writers never share one.
///
/// # Errors
///
/// The error of the file system when the file cannot be written or put in place; the old file is
/// then as it was.
pub fn replace_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a file needs a name"))?;
    let mut temporary_name = name.to_os_string();
    temporary_name.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let temporary = path.with_file_name(temporary_name);
    let written = (|| {
        let mut file = create_private(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
        return written;
    }
    #[cfg(unix)]
    if let Some(folder) = path.parent() {
        // So that the rename itself survives a power cut; the content is safe without it.
        let _ = File::open(folder).and_then(|folder| folder.sync_all());
    }
    Ok(())
}

/// A variable that holds an absolute path.
fn absolute(var: &impl Fn(&str) -> Option<OsString>, name: &str) -> Option<PathBuf> {
    var(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// The folders for `system`, given how to read variables and where the home folder is.
fn resolve(
    system: System,
    var: impl Fn(&str) -> Option<OsString>,
    home: Option<PathBuf>,
) -> Result<Paths, PathsError> {
    let under_home = |relative: &[&str]| -> Result<PathBuf, PathsError> {
        let mut path = home.clone().ok_or(PathsError::NoHome)?;
        path.extend(relative);
        Ok(path)
    };
    match system {
        System::Windows => {
            let local = match absolute(&var, "LOCALAPPDATA") {
                Some(path) => path,
                None => under_home(&["AppData", "Local"])?,
            };
            let roaming = match absolute(&var, "APPDATA") {
                Some(path) => path,
                None => under_home(&["AppData", "Roaming"])?,
            };
            let data = local.join(APP);
            Ok(Paths {
                logs: data.join("logs"),
                config: roaming.join(APP).join("config.toml"),
                data,
            })
        }
        System::MacOs => {
            let data = under_home(&["Library", "Application Support", APP])?;
            Ok(Paths {
                config: data.join("config.toml"),
                logs: under_home(&["Library", "Logs", APP])?,
                data,
            })
        }
        System::Other => {
            let base = |name: &str, fallback: &[&str]| -> Result<PathBuf, PathsError> {
                match absolute(&var, name) {
                    Some(path) => Ok(path),
                    None => under_home(fallback),
                }
            };
            Ok(Paths {
                data: base("XDG_DATA_HOME", &[".local", "share"])?.join(APP),
                config: base("XDG_CONFIG_HOME", &[".config"])?
                    .join(APP)
                    .join("config.toml"),
                logs: base("XDG_STATE_HOME", &[".local", "state"])?.join(APP),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from(if cfg!(windows) { r"C:\base" } else { "/base" })
    }

    fn environment(pairs: &[(&str, PathBuf)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, PathBuf)> = pairs
            .iter()
            .map(|(name, path)| ((*name).to_owned(), path.clone()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, path)| path.clone().into_os_string())
        }
    }

    // Mistake caught: a system keeping its files where another one does (data in the roaming
    // profile on Windows, logs beside the data on macOS), or an XDG variable that is relative
    // being followed, which would put files in whatever folder the service started in.
    #[test]
    fn each_system_follows_its_own_convention() {
        let home = root().join("home");

        let windows = resolve(
            System::Windows,
            environment(&[
                ("LOCALAPPDATA", root().join("local")),
                ("APPDATA", root().join("roaming")),
            ]),
            Some(home.clone()),
        )
        .expect("windows");
        assert_eq!(windows.data_dir(), root().join("local").join("hostspire"));
        assert_eq!(
            windows.config_file(),
            root().join("roaming").join("hostspire").join("config.toml")
        );
        assert_eq!(
            windows.log_dir(),
            root().join("local").join("hostspire").join("logs")
        );

        let mac = resolve(System::MacOs, environment(&[]), Some(home.clone())).expect("macos");
        assert_eq!(
            mac.data_dir(),
            home.join("Library")
                .join("Application Support")
                .join("hostspire")
        );
        assert_eq!(
            mac.log_dir(),
            home.join("Library").join("Logs").join("hostspire")
        );

        let linux = resolve(
            System::Other,
            environment(&[
                ("XDG_DATA_HOME", PathBuf::from("relative/share")),
                ("XDG_CONFIG_HOME", root().join("config")),
            ]),
            Some(home.clone()),
        )
        .expect("linux");
        assert_eq!(
            linux.data_dir(),
            home.join(".local").join("share").join("hostspire")
        );
        assert_eq!(
            linux.config_file(),
            root().join("config").join("hostspire").join("config.toml")
        );
        assert_eq!(
            linux.log_dir(),
            home.join(".local").join("state").join("hostspire")
        );
    }

    // Mistake caught: inventing a folder relative to the working directory when the home folder
    // is unknown, instead of saying what to set.
    #[test]
    fn without_a_home_folder_the_error_says_what_to_set() {
        let error = resolve(System::Other, environment(&[]), None).expect_err("no home");
        assert!(error.to_string().contains("HOME"));
    }

    // Mistake caught: a state file replaced through a temporary file that stays behind, or that
    // the next writer shares, so that two writers corrupt each other.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn replacing_a_file_swaps_its_content_and_leaves_nothing_behind() {
        let root = tempfile::tempdir().expect("a temporary folder");
        let file = root.path().join("state");

        replace_private(&file, b"one").expect("written");
        replace_private(&file, b"two").expect("written");

        assert_eq!(fs::read(&file).expect("read"), b"two");
        let names: Vec<_> = fs::read_dir(root.path())
            .expect("listed")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from("state")]);
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).expect("exists").permissions().mode() & 0o777
    }

    // Mistake caught: the data, log and configuration folders made with the default mode, which
    // lets another user of the machine read the database, or a folder that an earlier version
    // made open staying open.
    #[cfg(unix)]
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_private_folder_is_closed_to_everyone_else_even_when_it_was_open() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("a temporary folder");

        let made = root.path().join("above").join("hostspire");
        create_private_dir(&made).expect("made");
        assert_eq!(mode_of(&made), 0o700);

        let open = root.path().join("open");
        fs::create_dir(&open).expect("made");
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).expect("changed");
        create_private_dir(&open).expect("exists");
        assert_eq!(mode_of(&open), 0o700);
    }

    // Mistake caught: a file that holds the update state or the name of the installed command
    // made readable by others, or a file that was readable staying so when it is written again.
    #[cfg(unix)]
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_private_file_is_readable_by_its_owner_alone_even_when_it_existed() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("a temporary folder");
        let file = root.path().join("state");

        write_private(&file, b"one").expect("written");
        assert_eq!(mode_of(&file), 0o600);

        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("changed");
        write_private(&file, b"two").expect("written");
        assert_eq!(mode_of(&file), 0o600);
        assert_eq!(fs::read(&file).expect("read"), b"two");
    }
}
