//! The service as a Scheduled Task that runs at logon as the user with limited rights. The task
//! definition, its recovery and its life cycle are described in `wintask`, together with the
//! parsing of answers: the task is enabled while the service is meant to run and disabled while
//! it is stopped.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::command;
use crate::service::{
    InstallOutcome, Mechanism, Registration, RunState, ServiceError, ServiceSpec, ServiceStatus,
    registered_program_exists,
};
use crate::update::by_renaming;
use crate::wintask::{is_enabled, join_arguments, parse_action, parse_state, render_task};

const TIMEOUT: Duration = Duration::from_secs(60);

/// The Windows implementation of the service interface.
pub(crate) struct System;

fn tool(name: &str) -> Result<PathBuf, ServiceError> {
    let directory = super::system::system_directory().ok_or_else(|| {
        ServiceError::Unavailable("the Windows system directory is unknown".to_owned())
    })?;
    let path = if name == "powershell.exe" {
        directory.join("WindowsPowerShell").join("v1.0").join(name)
    } else {
        directory.join(name)
    };
    Ok(path)
}

fn run(
    step: &'static str,
    program: &str,
    arguments: &[&str],
) -> Result<command::Captured, ServiceError> {
    command::run(&tool(program)?, arguments, TIMEOUT)
        .map_err(|detail| ServiceError::Tool { step, detail })
}

fn current_user() -> Result<String, ServiceError> {
    let name = std::env::var("USERNAME")
        .ok()
        .filter(|name| !name.is_empty());
    let domain = std::env::var("USERDOMAIN")
        .ok()
        .filter(|domain| !domain.is_empty());
    match (domain, name) {
        (Some(domain), Some(name)) => Ok(format!("{domain}\\{name}")),
        (None, Some(name)) => Ok(name),
        _ => Err(ServiceError::Unavailable(
            "the signed-in user is unknown".to_owned(),
        )),
    }
}

/// The registered task definition, or `None` when there is no such task.
fn query_registration(name: &str) -> Result<Option<String>, ServiceError> {
    let output = run(
        "reading the scheduled task",
        "schtasks.exe",
        &["/Query", "/TN", name, "/XML"],
    )?;
    Ok(output.success.then_some(output.stdout))
}

fn run_state(name: &str) -> Result<RunState, ServiceError> {
    let script = format!(
        "$t = Get-ScheduledTask -TaskName '{name}' -ErrorAction Stop; \
         $i = Get-ScheduledTaskInfo -TaskName '{name}'; \"$($t.State) $($i.LastTaskResult)\""
    );
    let output = run(
        "reading the task state",
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", &script],
    )?;
    if output.success {
        Ok(parse_state(&output.stdout))
    } else {
        Err(ServiceError::Tool {
            step: "reading the task state",
            detail: output
                .stderr
                .lines()
                .next()
                .unwrap_or("PowerShell failed")
                .trim()
                .to_owned(),
        })
    }
}

fn require_installed(name: &str) -> Result<String, ServiceError> {
    query_registration(name)?.ok_or(ServiceError::NotInstalled)
}

fn schtasks(step: &'static str, arguments: &[&str]) -> Result<(), ServiceError> {
    let output = run(step, "schtasks.exe", arguments)?;
    if output.success {
        Ok(())
    } else {
        let detail = output
            .stderr
            .lines()
            .chain(output.stdout.lines())
            .find(|line| !line.trim().is_empty());
        Err(ServiceError::Tool {
            step,
            detail: detail.unwrap_or("schtasks failed").trim().to_owned(),
        })
    }
}

/// Enables or disables the task. A disabled task starts nothing, whatever its triggers say, so
/// this is what keeps a stopped service stopped and lets `start` bring it back.
fn set_enabled(name: &str, enabled: bool) -> Result<(), ServiceError> {
    let (step, switch) = if enabled {
        ("enabling the scheduled task", "/ENABLE")
    } else {
        ("disabling the scheduled task", "/DISABLE")
    };
    schtasks(step, &["/Change", "/TN", name, switch])
}

impl Mechanism for System {
    #[cfg(test)]
    fn registration(spec: &ServiceSpec) -> Result<String, ServiceError> {
        // What a new registration looks like: installing only registers, so it is disabled.
        Ok(render_task(spec, &current_user()?, false))
    }

    fn install(spec: &ServiceSpec) -> Result<InstallOutcome, ServiceError> {
        let previous = query_registration(&spec.name)?;
        let wanted = (
            spec.program.to_string_lossy().into_owned(),
            join_arguments(&spec.arguments),
        );
        if previous.as_deref().and_then(parse_action).as_ref() == Some(&wanted) {
            return Ok(InstallOutcome::Unchanged);
        }
        // A new registration is disabled until `start`; an updated one keeps its state, so a
        // service that runs keeps running and one that was stopped stays stopped.
        let enabled = previous.as_deref().is_some_and(is_enabled);
        let xml = render_task(spec, &current_user()?, enabled);
        // The scheduler reads the definition from a file, UTF-16 with a byte order mark.
        let path = std::env::temp_dir().join(format!("{}-{}.xml", spec.name, std::process::id()));
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&path, bytes).map_err(|source| ServiceError::File {
            action: "written",
            source,
        })?;
        let created = schtasks(
            "registering the scheduled task",
            &[
                "/Create",
                "/TN",
                &spec.name,
                "/XML",
                &path.to_string_lossy(),
                "/F",
            ],
        );
        // The definition names the user, so it does not stay in the temporary folder.
        let _ = std::fs::remove_file(&path);
        created?;
        Ok(if previous.is_some() {
            InstallOutcome::Updated
        } else {
            InstallOutcome::Created
        })
    }

    fn uninstall(name: &str) -> Result<(), ServiceError> {
        if query_registration(name)?.is_none() {
            return Ok(());
        }
        Self::stop(name)?;
        schtasks(
            "removing the scheduled task",
            &["/Delete", "/TN", name, "/F"],
        )
    }

    fn start(name: &str) -> Result<(), ServiceError> {
        require_installed(name)?;
        set_enabled(name, true)?;
        // A service that already runs is left alone, as on the other systems.
        if run_state(name)? == RunState::Running {
            return Ok(());
        }
        schtasks("starting the scheduled task", &["/Run", "/TN", name])
    }

    fn restart_self(name: &str) -> Result<(), ServiceError> {
        require_installed(name)?;
        set_enabled(name, true)?;
        if run_state(name)? == RunState::Running {
            // The definition ignores new instances while one runs, so the way to a new process
            // is to end this one: the caller may be that instance, and the trigger that fires
            // every minute starts the task again within a minute. Ending a task is not a
            // failure, so nothing counts it as one.
            schtasks("restarting the scheduled task", &["/End", "/TN", name])
        } else {
            schtasks("starting the scheduled task", &["/Run", "/TN", name])
        }
    }

    fn stop(name: &str) -> Result<(), ServiceError> {
        require_installed(name)?;
        // Whether it runs is read first: a disabled task reports `Disabled` whatever it does.
        let running = run_state(name)? == RunState::Running;
        // Disabled before it is ended, or the trigger that fires every minute would start it
        // again. It stays disabled until `start`.
        set_enabled(name, false)?;
        if running {
            schtasks("stopping the scheduled task", &["/End", "/TN", name])?;
        }
        Ok(())
    }

    fn status(spec: &ServiceSpec) -> Result<ServiceStatus, ServiceError> {
        let Some(xml) = query_registration(&spec.name)? else {
            return Ok(ServiceStatus {
                registration: Registration::NotInstalled,
                run: RunState::Stopped,
                program_exists: false,
            });
        };
        let wanted = (
            spec.program.to_string_lossy().into_owned(),
            join_arguments(&spec.arguments),
        );
        let registration = match parse_action(&xml) {
            Some(action) if action == wanted => Registration::Current,
            Some((program, _)) => Registration::Stale {
                registered_program: Some(program),
            },
            None => Registration::Stale {
                registered_program: None,
            },
        };
        let program_exists = registered_program_exists(spec, &registration);
        Ok(ServiceStatus {
            registration,
            run: run_state(&spec.name)?,
            program_exists,
        })
    }

    fn replace_executable(target: &Path, new: &Path, keep_as: &Path) -> Result<(), ServiceError> {
        by_renaming::replace(target, new, keep_as)
    }

    fn restore_executable(target: &Path, kept: &Path) -> Result<(), ServiceError> {
        by_renaming::restore(target, kept)
    }
}
