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

use std::env::consts::EXE_SUFFIX;
use std::ffi::OsString;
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
/// one place. Nothing here touches the disk.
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
}
