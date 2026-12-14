//! Registers hostspire as a per-user background service with the system's own mechanism: a
//! Scheduled Task on Windows, a `systemd --user` unit on Linux and a LaunchAgent on macOS.
//!
//! The functions, states and errors are the same everywhere. The service starts at login, runs
//! as the person with limited rights and without a window, restarts after a failure and runs at
//! low priority. Nothing here starts a thread or retries, and each call performs one step, with
//! one wait: on macOS, unloading an agent waits (up to 30 s) until launchd has let go of it,
//! because loading it again before then fails. The supervisor of the daemon owns time otherwise.

use std::path::{Path, PathBuf};

use crate::os;

/// What to register.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSpec {
    /// Name of the registration: ASCII letters, digits, `-` and `.`, starting with a letter or a
    /// digit.
    pub name: String,
    /// Absolute path of the service's own copy of the executable, in the data folder. It is not
    /// the installed command: that one is never run by the service, so a package manager can
    /// replace it at any time, on Windows too. The file must exist when the service starts, and
    /// [`status`] reports when it does not. On Windows it must be a windowless executable.
    pub program: PathBuf,
    /// Arguments passed to the executable.
    pub arguments: Vec<String>,
    /// One line that says what the service is.
    pub description: String,
}

/// What [`install`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallOutcome {
    /// There was no registration and one was made.
    Created,
    /// The registration differed and was replaced.
    Updated,
    /// The registration was already what this version expects and nothing was touched.
    Unchanged,
}

/// How the registration compares with what this version expects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registration {
    /// Nothing is registered under this name.
    NotInstalled,
    /// The registration is what this version of hostspire would write.
    Current,
    /// The registration differs, typically because the executable moved after an upgrade. Run
    /// install again to repair it.
    Stale {
        /// The executable the registration points to, when it can be read.
        registered_program: Option<String>,
    },
}

/// Whether the registered program is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    /// The program is running.
    Running,
    /// The program is not running, or nothing is registered.
    Stopped,
    /// The program's last run ended in failure and it is not running.
    Failed,
}

/// The registration and the run state of a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceStatus {
    /// How the registration compares with what this version expects.
    pub registration: Registration,
    /// Whether the program is running.
    pub run: RunState,
    /// Whether the file the registration points to exists. It is `false` when nothing is
    /// registered, when the registered path cannot be read and when the file is gone, for
    /// example after the data folder was cleaned or an update was cut short. Copy the
    /// executable to [`ServiceSpec::program`] again to repair it.
    pub program_exists: bool,
}

/// Why a service operation failed. Every message says what failed and what to do.
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    /// The name or a field of the spec cannot be registered safely.
    #[error("the service {field} is not valid: {reason}; correct it and try again")]
    Invalid {
        /// Which field.
        field: &'static str,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// The operation needs a registration and there is none.
    #[error("the service is not installed; install it first")]
    NotInstalled,
    /// The system's service tool is missing or did not do what was asked.
    #[error("{step} failed: {detail}")]
    Tool {
        /// What was being done.
        step: &'static str,
        /// What the tool or the system said, without paths.
        detail: String,
    },
    /// A registration file could not be written or removed.
    #[error("the service registration file could not be {action}: {source}")]
    File {
        /// What was being done: `written`, `read` or `removed`.
        action: &'static str,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// An executable could not be replaced or restored. The message says which step failed and
    /// in what state it left the files.
    #[error("{action}: {source}")]
    Executable {
        /// What failed and what state it left, as a sentence without paths.
        action: &'static str,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// The system has no per-user service mechanism, or this one is not reachable, for example
    /// without a login session.
    #[error("per-user services are not available here: {0}")]
    Unavailable(String),
}

/// The one interface every system implements with the same signatures, so a missing function
/// fails to compile on every system.
pub(crate) trait Mechanism {
    /// The registration this version writes, as text, without touching the system. On Windows
    /// only the tests ask for it, because the scheduler rewrites what it stores.
    #[cfg(any(not(windows), test))]
    fn registration(spec: &ServiceSpec) -> Result<String, ServiceError>;
    /// Registers the service to start at login, or updates the registration, and changes
    /// nothing else: a service that runs keeps running, and a new registration does not start
    /// the program: `start` does. Linux and macOS also start it at the next login; on Windows the
    /// registration stays disabled until `start`, so that a stopped service stays stopped.
    fn install(spec: &ServiceSpec) -> Result<InstallOutcome, ServiceError>;
    /// Stops and removes the registration. Data is kept.
    fn uninstall(name: &str) -> Result<(), ServiceError>;
    /// Starts the registered program now.
    fn start(name: &str) -> Result<(), ServiceError>;
    /// Stops the program and leaves the registration.
    fn stop(name: &str) -> Result<(), ServiceError>;
    /// Keeps the system from starting the program on its own until `start`, and leaves one that
    /// runs alone. Returns whether there was anything to keep it from.
    fn hold(name: &str) -> Result<bool, ServiceError>;
    /// Asks the system to stop and start the program again, in a request that does not depend
    /// on the caller surviving it, and without counting as a failure. Windows ends the program
    /// and its trigger that fires every minute starts it again, so the new one runs within a
    /// minute there.
    fn restart_self(name: &str) -> Result<(), ServiceError>;
    /// Reads the registration alone, which is all that asking whether there is one takes.
    fn registered(spec: &ServiceSpec) -> Result<Registration, ServiceError>;
    /// Reads the registration and the run state.
    fn status(spec: &ServiceSpec) -> Result<ServiceStatus, ServiceError>;
    /// Puts `new` at the path of `target`, which may be running, and keeps the previous file
    /// under `keep_as`.
    fn replace_executable(target: &Path, new: &Path, keep_as: &Path) -> Result<(), ServiceError>;
    /// Puts the file kept under `kept` back at the path of `target`, which may be running.
    fn restore_executable(target: &Path, kept: &Path) -> Result<(), ServiceError>;
}

/// The part of [`ServiceSpec`] that is written into registration files, checked once so the
/// per-system writers can quote without being the last line of defence.
pub(crate) fn validate(spec: &ServiceSpec) -> Result<(), ServiceError> {
    validate_name(&spec.name)?;
    if !spec.program.is_absolute() {
        return Err(ServiceError::Invalid {
            field: "program",
            reason: "the path is not absolute",
        });
    }
    let clean = |text: &str| !text.chars().any(char::is_control);
    if !clean(&spec.program.to_string_lossy()) {
        return Err(ServiceError::Invalid {
            field: "program",
            reason: "the path contains a control character",
        });
    }
    if spec.arguments.iter().any(|argument| !clean(argument)) {
        return Err(ServiceError::Invalid {
            field: "arguments",
            reason: "an argument contains a control character",
        });
    }
    if !clean(&spec.description) {
        return Err(ServiceError::Invalid {
            field: "description",
            reason: "the text contains a control character",
        });
    }
    Ok(())
}

/// A name is safe to use in a file name, a command and an XML document.
pub(crate) fn validate_name(name: &str) -> Result<(), ServiceError> {
    let mut chars = name.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    if first_ok && rest_ok && name.len() <= 64 {
        Ok(())
    } else {
        Err(ServiceError::Invalid {
            field: "name",
            reason: "use up to 64 ASCII letters, digits, '-' and '.', starting with a letter or digit",
        })
    }
}

/// Escapes text for an XML element or attribute. Windows and macOS write XML registrations.
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn xml_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// Reverses [`xml_escape`].
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(any(not(windows), test))]
/// Compares what is registered with what this version writes.
pub(crate) fn compare(
    expected: &str,
    registered: Option<&str>,
    registered_program: impl FnOnce(&str) -> Option<String>,
) -> Registration {
    match registered {
        None => Registration::NotInstalled,
        Some(text) if text == expected => Registration::Current,
        Some(text) => Registration::Stale {
            registered_program: registered_program(text),
        },
    }
}

/// Whether the executable that `registration` points to exists, for the status. A registration
/// that is current points to the spec's program; a stale one to whatever it names.
pub(crate) fn registered_program_exists(spec: &ServiceSpec, registration: &Registration) -> bool {
    match registration {
        Registration::NotInstalled
        | Registration::Stale {
            registered_program: None,
        } => false,
        Registration::Current => spec.program.is_file(),
        Registration::Stale {
            registered_program: Some(program),
        } => Path::new(program).is_file(),
    }
}

#[cfg(any(not(windows), test))]
/// Writes `contents` to `path` when it differs from what is there, creating folders. Says what
/// happened.
pub(crate) fn write_if_changed(
    path: &std::path::Path,
    contents: &str,
) -> Result<InstallOutcome, ServiceError> {
    let io = |action| move |source| ServiceError::File { action, source };
    let previous = std::fs::read_to_string(path).ok();
    if previous.as_deref() == Some(contents) {
        return Ok(InstallOutcome::Unchanged);
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(io("written"))?;
    }
    std::fs::write(path, contents).map_err(io("written"))?;
    Ok(if previous.is_some() {
        InstallOutcome::Updated
    } else {
        InstallOutcome::Created
    })
}

/// Registers the service to start at login, or updates the registration. A service that is
/// running keeps running, and installing does not start one that is not: [`start`] does.
/// Linux and macOS start it at the next login too; on Windows the Scheduled Task stays disabled
/// until [`start`], and [`stop`] disables it again, so a stopped service stays stopped.
///
/// # Errors
/// [`ServiceError::Invalid`] when the spec cannot be registered safely; [`ServiceError::Tool`],
/// [`ServiceError::File`] or [`ServiceError::Unavailable`] when the system refuses.
pub fn install(spec: &ServiceSpec) -> Result<InstallOutcome, ServiceError> {
    validate(spec)?;
    os::service::System::install(spec)
}

/// Stops the service and removes its registration. The data is kept.
///
/// # Errors
/// [`ServiceError::Invalid`] for a bad name; otherwise as [`install`]. Removing a service that is
/// not installed succeeds.
pub fn uninstall(name: &str) -> Result<(), ServiceError> {
    validate_name(name)?;
    os::service::System::uninstall(name)
}

/// Starts the service now.
///
/// # Errors
/// [`ServiceError::NotInstalled`] when nothing is registered; otherwise as [`install`].
pub fn start(name: &str) -> Result<(), ServiceError> {
    validate_name(name)?;
    os::service::System::start(name)
}

/// Stops the service and leaves it registered.
///
/// # Errors
/// [`ServiceError::NotInstalled`] when nothing is registered; otherwise as [`install`].
pub fn stop(name: &str) -> Result<(), ServiceError> {
    validate_name(name)?;
    os::service::System::stop(name)
}

/// Keeps the system from starting the service on its own until [`start`], and leaves one that runs
/// alone, so that a service that is then asked to stop is not started again in between. Returns
/// whether the system would have started it. On Linux and macOS a service that stopped because it
/// was asked to is not started again, so there is nothing to do and the answer is `false`.
///
/// # Errors
/// [`ServiceError::Tool`] when the system refuses. Nothing registered is not an error.
pub fn hold(name: &str) -> Result<bool, ServiceError> {
    validate_name(name)?;
    os::service::System::hold(name)
}

/// Stops the service if it runs, then starts it. Not for the service itself: stopping it ends the
/// caller before it can start anything, so use [`restart_self`] from inside.
///
/// # Errors
/// As [`start`] and [`stop`].
pub fn restart(name: &str) -> Result<(), ServiceError> {
    stop(name)?;
    start(name)
}

/// Restarts the service from inside itself, so that a new copy of the executable, put in place
/// by [`crate::replace_executable`], starts under the same registration.
///
/// The system performs the restart on its own: it ends this process and starts the program
/// again (on Windows within a minute, when its trigger next fires), so the call may not
/// return. It is a deliberate stop and start, not a
/// failure, so it does not count toward the restarts after a failure. Finish and save what must
/// be kept before calling, because the system may end the process at once, as Windows does.
/// Called from another process it restarts the service in the same way.
///
/// # Errors
/// [`ServiceError::NotInstalled`] when nothing is registered; otherwise as [`install`].
pub fn restart_self(name: &str) -> Result<(), ServiceError> {
    validate_name(name)?;
    os::service::System::restart_self(name)
}

/// Compares the registration with what this version of hostspire would write. It does not ask
/// whether the program runs, which takes Windows seconds to say; [`status`] does.
///
/// # Errors
/// As [`status`].
pub fn registration(spec: &ServiceSpec) -> Result<Registration, ServiceError> {
    validate(spec)?;
    os::service::System::registered(spec)
}

/// Compares the registration with what this version of hostspire would write and reports
/// whether the program runs.
///
/// # Errors
/// [`ServiceError::Invalid`] when the spec is not valid; [`ServiceError::Tool`] or
/// [`ServiceError::Unavailable`] when the system cannot be asked.
pub fn status(spec: &ServiceSpec) -> Result<ServiceStatus, ServiceError> {
    validate(spec)?;
    os::service::System::status(spec)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use crate::windows;
    use crate::{linux, macos};

    fn spec() -> ServiceSpec {
        ServiceSpec {
            name: "hostspire".to_owned(),
            program: PathBuf::from(if cfg!(windows) {
                r"C:\Tools\hostspired.exe"
            } else {
                "/opt/hostspire/hostspired"
            }),
            arguments: vec!["run".to_owned(), "--config".to_owned(), "a b".to_owned()],
            description: "Hostspire telemetry".to_owned(),
        }
    }

    /// The same function names and signatures on every system, so that a missing one fails to
    /// compile. Linux and macOS compile everywhere in tests; Windows only on Windows.
    #[test]
    fn every_system_module_has_the_same_interface() {
        macro_rules! interface {
            ($os:ident) => {{
                let _: fn() -> Vec<Box<dyn crate::source::Source>> = $os::sources;
                let _: fn() -> Box<dyn crate::source::ForegroundSource> = $os::foreground;
                let _: fn(&mut crate::InventoryReport) = $os::inventory;
                let _: fn(time::OffsetDateTime, usize) -> crate::EventRead = $os::events;
                let _: fn() -> Option<usize> = $os::open_handle_count;
                let _: fn(&std::path::Path) -> crate::ExecutableInfo = $os::executable_info;
                let _: fn() -> crate::GameRoots = $os::game_roots;
                let _: fn(&str, crate::session::Stop) -> Result<(), crate::SessionError> =
                    $os::wait_for_session_end;
                let _: fn() -> Option<PathBuf> = $os::probe_directory;
                let _: fn(&ServiceSpec) -> Result<String, ServiceError> =
                    <$os::service::System as Mechanism>::registration;
                let _: fn(&ServiceSpec) -> Result<InstallOutcome, ServiceError> =
                    <$os::service::System as Mechanism>::install;
                let _: fn(&str) -> Result<(), ServiceError> =
                    <$os::service::System as Mechanism>::uninstall;
                let _: fn(&str) -> Result<(), ServiceError> =
                    <$os::service::System as Mechanism>::start;
                let _: fn(&str) -> Result<(), ServiceError> =
                    <$os::service::System as Mechanism>::stop;
                let _: fn(&str) -> Result<bool, ServiceError> =
                    <$os::service::System as Mechanism>::hold;
                let _: fn(&ServiceSpec) -> Result<Registration, ServiceError> =
                    <$os::service::System as Mechanism>::registered;
                let _: fn(&ServiceSpec) -> Result<ServiceStatus, ServiceError> =
                    <$os::service::System as Mechanism>::status;
                let _: fn(&str) -> Result<(), ServiceError> =
                    <$os::service::System as Mechanism>::restart_self;
                let _: fn(&Path, &Path, &Path) -> Result<(), ServiceError> =
                    <$os::service::System as Mechanism>::replace_executable;
                let _: fn(&Path, &Path) -> Result<(), ServiceError> =
                    <$os::service::System as Mechanism>::restore_executable;
            }};
        }
        interface!(linux);
        interface!(macos);
        #[cfg(windows)]
        interface!(windows);
    }

    #[test]
    fn each_system_registers_the_agreed_guarantees() {
        let unit = linux::service::render_unit(&spec());
        for line in [
            "Restart=on-failure",
            "RestartSec=30",
            "StartLimitBurst=3",
            "StartLimitIntervalSec=600",
            "Nice=10",
            "WantedBy=default.target",
        ] {
            assert!(unit.lines().any(|l| l == line), "unit lacks {line}");
        }
        let plist = macos::service::render_plist(&spec());
        for needle in [
            "<key>RunAtLoad</key>\n  <true/>",
            "<key>SuccessfulExit</key>\n    <false/>",
            "<integer>30</integer>",
            "<string>Background</string>",
        ] {
            assert!(plist.contains(needle), "plist lacks {needle}");
        }
        let task = crate::wintask::render_task(&spec(), r"PC\person", true);
        for needle in [
            "<LogonTrigger>",
            "<UserId>PC\\person</UserId>",
            "<RunLevel>LeastPrivilege</RunLevel>",
            "<Priority>7</Priority>",
            "<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
            "<Interval>PT1M</Interval>",
            "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
        ] {
            assert!(task.contains(needle), "task lacks {needle}");
        }
    }

    #[test]
    fn hostile_values_cannot_leave_their_field_in_any_registration() {
        let evil = r#"x" ; rm -rf ~ #%h $HOME </string><string>y</string><Exec> & <"#;
        let mut hostile = spec();
        hostile.arguments = vec![evil.to_owned()];
        hostile.description = "line one & <two>".to_owned();
        // Quoting keeps one ExecStart line and the executable intact.
        let unit = linux::service::render_unit(&hostile);
        assert_eq!(
            unit.lines().filter(|l| l.starts_with("ExecStart=")).count(),
            1
        );
        assert_eq!(
            linux::service::parse_program(&unit).as_deref(),
            hostile.program.to_str()
        );
        assert!(
            unit.contains("$$HOME") && unit.contains("%%h"),
            "variables and specifiers are escaped"
        );
        // Escaping keeps the XML documents well formed: the markup in the value is inert.
        let plist = macos::service::render_plist(&hostile);
        assert!(!plist.contains("</string><string>y"));
        assert_eq!(
            macos::service::parse_program(&plist).as_deref(),
            hostile.program.to_str()
        );
        let task = crate::wintask::render_task(&hostile, "u", true);
        assert!(!task.contains("<Exec> &") && !task.contains("<two>"));
        // Names and fields that could break out are refused before anything is written.
        for bad in ["a/b", "..", "a b", "a;b", "", "-x", "a\nb"] {
            let mut invalid = spec();
            invalid.name = bad.to_owned();
            assert!(
                matches!(
                    validate(&invalid),
                    Err(ServiceError::Invalid { field: "name", .. })
                ),
                "{bad:?}"
            );
        }
        let mut relative = spec();
        relative.program = PathBuf::from("hostspired");
        assert!(validate(&relative).is_err());
        let mut newline = spec();
        newline.arguments = vec!["a\nExecStart=/bin/sh".to_owned()];
        assert!(validate(&newline).is_err());
    }

    #[test]
    fn a_registration_for_another_executable_is_stale_and_names_it() {
        let current = linux::service::render_unit(&spec());
        let mut moved = spec();
        moved.program = PathBuf::from(if cfg!(windows) {
            r"D:\old\hostspired.exe"
        } else {
            "/old/hostspired"
        });
        let stale = linux::service::render_unit(&moved);
        let expected = |text: Option<&str>| compare(&current, text, linux::service::parse_program);
        assert_eq!(expected(Some(&current)), Registration::Current);
        assert_eq!(expected(None), Registration::NotInstalled);
        assert_eq!(
            expected(Some(&stale)),
            Registration::Stale {
                registered_program: moved.program.to_str().map(str::to_owned)
            }
        );
    }

    // Mistake caught: the status calls a service healthy when its own copy of the executable is
    // gone, for example after the data folder was cleaned or an update was cut short.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_status_says_when_the_registered_program_is_missing() {
        let folder = tempfile::tempdir().expect("a folder");
        let mut present = spec();
        present.program = folder.path().join("program");
        std::fs::write(&present.program, "x").expect("a program");
        let elsewhere = folder.path().join("old-program");
        let stale = |program: Option<&Path>| Registration::Stale {
            registered_program: program.map(|path| path.to_string_lossy().into_owned()),
        };
        assert!(registered_program_exists(&present, &Registration::Current));
        assert!(!registered_program_exists(
            &present,
            &Registration::NotInstalled
        ));
        // A stale registration is judged by the file it names, not by the spec.
        assert!(!registered_program_exists(
            &present,
            &stale(Some(&elsewhere))
        ));
        assert!(registered_program_exists(
            &present,
            &stale(Some(&present.program))
        ));
        assert!(!registered_program_exists(&present, &stale(None)));
        std::fs::remove_file(&present.program).expect("removed");
        assert!(!registered_program_exists(&present, &Registration::Current));
    }

    // Mistake caught: a registration that is updated while launchd is about to start the program taken
    // for one of a stopped service, so that nothing starts it again until the next login.
    #[test]
    fn an_agent_that_macos_is_about_to_start_counts_as_on() {
        assert!(macos::service::is_on("\tstate = running\n"));
        assert!(macos::service::is_on("\tstate = spawn scheduled\n"));
        assert!(!macos::service::is_on("\tstate = not running\n"));
        assert!(!macos::service::is_on(""), "nothing is loaded");
    }

    #[test]
    fn run_states_are_read_from_each_systems_own_report() {
        assert_eq!(
            linux::service::parse_state("ActiveState=active\nResult=success\n"),
            RunState::Running
        );
        assert_eq!(
            linux::service::parse_state("ActiveState=activating\nResult=exit-code\n"),
            RunState::Failed,
            "a program that keeps failing does not run between its attempts"
        );
        assert_eq!(
            linux::service::parse_state("ActiveState=failed\nResult=exit-code\n"),
            RunState::Failed
        );
        assert_eq!(
            linux::service::parse_state("ActiveState=inactive\nResult=success\n"),
            RunState::Stopped
        );
        assert_eq!(
            macos::service::parse_state("\tstate = running\n\tlast exit code = (never exited)\n"),
            RunState::Running
        );
        assert_eq!(
            macos::service::parse_state("\tstate = not running\n\tlast exit code = 1\n"),
            RunState::Failed
        );
        assert_eq!(
            macos::service::parse_state("\tstate = not running\n\tlast exit code = 0\n"),
            RunState::Stopped
        );
    }
}
