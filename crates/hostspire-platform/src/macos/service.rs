//! The service as a LaunchAgent that starts at login.
//!
//! launchd restarts a job that exits with a failure after `ThrottleInterval` seconds, with no
//! limit on the number of restarts, so "at most 3 in 10 minutes" is not expressible: the restart
//! delay is 30 seconds and launchd keeps trying.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::command;
use crate::service::{
    InstallOutcome, Mechanism, Registration, RunState, ServiceError, ServiceSpec, ServiceStatus,
    compare, registered_program_exists, write_if_changed, xml_escape, xml_unescape,
};
use crate::update::by_link;

const TIMEOUT: Duration = Duration::from_secs(30);

/// `kickstart` is answered only when the new process runs, and launchd keeps a job that started less
/// than `ThrottleInterval` ago waiting for the rest of it.
const KICKSTART_TIMEOUT: Duration = Duration::from_secs(90);

/// The macOS implementation of the service interface.
pub(crate) struct System;

/// The LaunchAgent property list.
pub(crate) fn render_plist(spec: &ServiceSpec) -> String {
    let arguments = std::iter::once(spec.program.to_string_lossy().into_owned())
        .chain(spec.arguments.iter().cloned())
        .map(|argument| format!("    <string>{}</string>\n", xml_escape(&argument)))
        .collect::<String>();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>Label</key>\n  <string>{label}</string>\n\
  <key>ProgramArguments</key>\n  <array>\n{arguments}  </array>\n\
  <key>RunAtLoad</key>\n  <true/>\n\
  <key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>\n\
  <key>ThrottleInterval</key>\n  <integer>30</integer>\n\
  <key>ProcessType</key>\n  <string>Background</string>\n\
  <key>LowPriorityIO</key>\n  <true/>\n\
  <key>Nice</key>\n  <integer>10</integer>\n\
</dict>\n\
</plist>\n",
        label = xml_escape(&spec.name),
    )
}

/// The first `ProgramArguments` string, which is the executable.
pub(crate) fn parse_program(plist: &str) -> Option<String> {
    let after = plist.split("<key>ProgramArguments</key>").nth(1)?;
    let start = after.find("<string>")? + "<string>".len();
    let end = after[start..].find("</string>")? + start;
    Some(xml_unescape(&after[start..end]))
}

/// Reads the `state = ...` line of `launchctl print`.
pub(crate) fn parse_state(print: &str) -> RunState {
    let value = |key: &str| {
        print
            .lines()
            .map(str::trim)
            .find_map(|line| line.strip_prefix(key))
            .map(|rest| rest.trim_start_matches([' ', '=']).trim())
    };
    if value("state").is_some_and(|state| state == "running") {
        return RunState::Running;
    }
    // `last exit code = 0` after a clean exit, a non-zero number after a failure and
    // `(never exited)` before the first exit.
    match value("last exit code").and_then(|code| code.parse::<i64>().ok()) {
        Some(code) if code != 0 => RunState::Failed,
        _ => RunState::Stopped,
    }
}

/// Whether `launchctl print` shows an agent that runs or that launchd is about to start: right after it
/// was loaded, and while it waits to be started again after a failure, its state is another than
/// `running`, such as `spawn scheduled`.
pub(crate) fn is_on(print: &str) -> bool {
    print
        .lines()
        .find_map(|line| line.trim().strip_prefix("state = "))
        .is_some_and(|state| state.trim() != "not running")
}

fn plist_path(name: &str) -> Result<PathBuf, ServiceError> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| ServiceError::Unavailable("the home folder is unknown".to_owned()))?;
    Ok(home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{name}.plist")))
}

fn launchctl(step: &'static str, arguments: &[&str]) -> Result<command::Captured, ServiceError> {
    let timeout = if arguments.first() == Some(&"kickstart") {
        KICKSTART_TIMEOUT
    } else {
        TIMEOUT
    };
    command::run(std::path::Path::new("/bin/launchctl"), arguments, timeout)
        .map_err(|detail| ServiceError::Tool { step, detail })
}

/// `gui/<uid>`, the domain of the logged-in user's agents.
fn domain() -> Result<String, ServiceError> {
    let output =
        command::run(std::path::Path::new("/usr/bin/id"), &["-u"], TIMEOUT).map_err(|detail| {
            ServiceError::Tool {
                step: "finding the user",
                detail,
            }
        })?;
    let uid = output.stdout.trim();
    if output.success && !uid.is_empty() && uid.chars().all(|c| c.is_ascii_digit()) {
        Ok(format!("gui/{uid}"))
    } else {
        Err(ServiceError::Unavailable(
            "the user id could not be read".to_owned(),
        ))
    }
}

fn checked(step: &'static str, arguments: &[&str]) -> Result<(), ServiceError> {
    let output = launchctl(step, arguments)?;
    if output.success {
        Ok(())
    } else {
        let detail = output.stderr.lines().find(|line| !line.trim().is_empty());
        Err(ServiceError::Tool {
            step,
            detail: detail
                .unwrap_or("launchctl failed; is the user logged in?")
                .trim()
                .to_owned(),
        })
    }
}

/// Unloads the agent, which stops it, and waits until launchd has let go of it: `bootout` may
/// answer before that, and loading the agent again would then fail. This is the one place of the
/// crate that waits (up to [`TIMEOUT`], one `launchctl print` every 200 ms), because launchd
/// offers nothing to wait on.
fn unload(step: &'static str, name: &str) -> Result<(), ServiceError> {
    let domain = domain()?;
    let outcome = checked(step, &["bootout", &format!("{domain}/{name}")]);
    let started = Instant::now();
    while loaded_in(&domain, name)?.is_some() {
        if started.elapsed() >= TIMEOUT {
            return outcome.and(Err(ServiceError::Tool {
                step,
                detail: "the agent is still loaded".to_owned(),
            }));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

/// The output of `launchctl print` when the agent is loaded.
fn loaded(name: &str) -> Result<Option<String>, ServiceError> {
    loaded_in(&domain()?, name)
}

/// As [`loaded`], in a domain that is known already, so that a wait does not start `id` again on
/// every look.
fn loaded_in(domain: &str, name: &str) -> Result<Option<String>, ServiceError> {
    let target = format!("{domain}/{name}");
    let output = launchctl("reading the agent state", &["print", &target])?;
    Ok(output.success.then_some(output.stdout))
}

impl Mechanism for System {
    fn registration(spec: &ServiceSpec) -> Result<String, ServiceError> {
        Ok(render_plist(spec))
    }

    fn install(spec: &ServiceSpec) -> Result<InstallOutcome, ServiceError> {
        let plist = Self::registration(spec)?;
        let path = plist_path(&spec.name)?;
        let outcome = write_if_changed(&path, &plist)?;
        // Install only registers: the file is what the next login loads, and `start` loads it
        // now. Loading an agent starts it (`RunAtLoad`), so a registration that is not loaded is
        // left alone, and one that is loaded is replaced only to put the new definition in
        // effect, which launchd applies only after the agent is unloaded.
        if outcome != InstallOutcome::Unchanged
            && let Some(previous) = loaded(&spec.name)?
        {
            let was_on = is_on(&previous);
            unload("unloading the old definition", &spec.name)?;
            if was_on {
                // Loading starts it again, as it ran before.
                checked(
                    "loading the agent",
                    &["bootstrap", &domain()?, &path.to_string_lossy()],
                )?;
            }
        }
        Ok(outcome)
    }

    fn uninstall(name: &str) -> Result<(), ServiceError> {
        let path = plist_path(name)?;
        if loaded(name)?.is_some() {
            unload("unloading the agent", name)?;
        }
        if path.is_file() {
            std::fs::remove_file(&path).map_err(|source| ServiceError::File {
                action: "removed",
                source,
            })?;
        }
        Ok(())
    }

    fn start(name: &str) -> Result<(), ServiceError> {
        let path = plist_path(name)?;
        if !path.is_file() {
            return Err(ServiceError::NotInstalled);
        }
        if loaded(name)?.is_none() {
            checked(
                "loading the agent",
                &["bootstrap", &domain()?, &path.to_string_lossy()],
            )?;
        }
        checked(
            "starting the agent",
            &["kickstart", &format!("{}/{name}", domain()?)],
        )
    }

    fn stop(name: &str) -> Result<(), ServiceError> {
        if !plist_path(name)?.is_file() {
            return Err(ServiceError::NotInstalled);
        }
        if loaded(name)?.is_some() {
            // An agent that is only killed is started again when it does not leave with success.
            // Unloaded, it stays stopped until `start` or the next login loads it.
            unload("stopping the agent", name)?;
        }
        Ok(())
    }

    fn hold(_name: &str) -> Result<bool, ServiceError> {
        // A program that ended because it was asked to is not started again.
        Ok(false)
    }

    fn registered(spec: &ServiceSpec) -> Result<Registration, ServiceError> {
        let expected = Self::registration(spec)?;
        let registered = std::fs::read_to_string(plist_path(&spec.name)?).ok();
        Ok(compare(&expected, registered.as_deref(), parse_program))
    }

    fn status(spec: &ServiceSpec) -> Result<ServiceStatus, ServiceError> {
        let registration = Self::registered(spec)?;
        let run = match loaded(&spec.name)? {
            Some(print) => parse_state(&print),
            None => RunState::Stopped,
        };
        let program_exists = registered_program_exists(spec, &registration);
        Ok(ServiceStatus {
            registration,
            run,
            program_exists,
        })
    }

    fn restart_self(name: &str) -> Result<(), ServiceError> {
        let path = plist_path(name)?;
        if !path.is_file() {
            return Err(ServiceError::NotInstalled);
        }
        if loaded(name)?.is_none() {
            checked(
                "loading the agent",
                &["bootstrap", &domain()?, &path.to_string_lossy()],
            )?;
        }
        // launchd itself stops the job and starts it again, so the request does not depend on
        // this process surviving it, and it is not an exit that `KeepAlive` takes for a failure.
        checked(
            "restarting the agent",
            &["kickstart", "-k", &format!("{}/{name}", domain()?)],
        )
    }

    fn replace_executable(target: &Path, new: &Path, keep_as: &Path) -> Result<(), ServiceError> {
        by_link::replace(target, new, keep_as)
    }

    fn restore_executable(target: &Path, kept: &Path) -> Result<(), ServiceError> {
        by_link::restore(target, kept)
    }
}
