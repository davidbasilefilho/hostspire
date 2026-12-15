//! The service as a `systemd --user` unit that starts at login.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::command;
use crate::service::{
    InstallOutcome, Mechanism, Registration, RunState, ServiceError, ServiceSpec, ServiceStatus,
    compare, registered_program_exists, write_if_changed,
};
use crate::update::by_link;

const TIMEOUT: Duration = Duration::from_secs(30);

/// The Linux implementation of the service interface.
pub(crate) struct System;

/// systemd's own quoting: double quotes, with `\`, `"` and the specifier and variable
/// characters `%` and `$` doubled or escaped.
pub(crate) fn quote(argument: &str) -> String {
    let mut quoted = String::from("\"");
    for c in argument.chars() {
        match c {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '%' => quoted.push_str("%%"),
            '$' => quoted.push_str("$$"),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

/// The unit file. The exit codes that end the restarts are those of the service for a wrong command
/// line, an invalid configuration, another running instance and unusable storage.
pub(crate) fn render_unit(spec: &ServiceSpec) -> String {
    let command = std::iter::once(spec.program.to_string_lossy().into_owned())
        .chain(spec.arguments.iter().cloned())
        .map(|part| quote(&part))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "[Unit]\n\
Description={description}\n\
StartLimitIntervalSec=600\n\
StartLimitBurst=3\n\
\n\
[Service]\n\
Type=simple\n\
ExecStart={command}\n\
Restart=on-failure\n\
RestartSec=30\n\
RestartPreventExitStatus=2 3 4 5\n\
Nice=10\n\
\n\
[Install]\n\
WantedBy=default.target\n",
        description = spec.description.replace('%', "%%"),
    )
}

/// The executable named by `ExecStart=`.
pub(crate) fn parse_program(unit: &str) -> Option<String> {
    let line = unit
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart="))?;
    let rest = line.trim().strip_prefix('"')?;
    let mut program = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(program),
            '\\' => program.push(chars.next()?),
            other => program.push(other),
        }
    }
    None
}

/// Reads `ActiveState=` and `Result=` of `systemctl show`. A unit that waits to be started again after a
/// failure is `activating` with the result of that failure, and it does not run.
pub(crate) fn parse_state(show: &str) -> RunState {
    let value = |key: &str| {
        show.lines()
            .find_map(|line| {
                line.strip_prefix(key)
                    .and_then(|rest| rest.strip_prefix('='))
            })
            .map(str::trim)
    };
    match (value("ActiveState"), value("Result")) {
        (Some("active" | "reloading"), _) | (Some("activating"), Some("success")) => {
            RunState::Running
        }
        (Some("failed"), _) => RunState::Failed,
        (_, Some(result)) if result != "success" && !result.is_empty() => RunState::Failed,
        _ => RunState::Stopped,
    }
}

fn unit_path(name: &str) -> Result<PathBuf, ServiceError> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or_else(|| {
            ServiceError::Unavailable("the configuration folder is unknown".to_owned())
        })?;
    Ok(base
        .join("systemd")
        .join("user")
        .join(format!("{name}.service")))
}

fn systemctl(step: &'static str, arguments: &[&str]) -> Result<command::Captured, ServiceError> {
    let program = ["/usr/bin/systemctl", "/bin/systemctl"]
        .iter()
        .map(Path::new)
        .find(|path| path.is_file())
        .ok_or_else(|| {
            ServiceError::Unavailable(
                "systemctl is not installed, so there is no systemd".to_owned(),
            )
        })?;
    let mut all = vec!["--user"];
    all.extend(arguments);
    let output = command::run(program, &all, TIMEOUT)
        .map_err(|detail| ServiceError::Tool { step, detail })?;
    Ok(output)
}

fn checked(step: &'static str, arguments: &[&str]) -> Result<(), ServiceError> {
    let output = systemctl(step, arguments)?;
    if output.success {
        Ok(())
    } else {
        let detail = output.stderr.lines().find(|line| !line.trim().is_empty());
        Err(ServiceError::Tool {
            step,
            detail: detail
                .unwrap_or("systemctl failed; is a user session running?")
                .trim()
                .to_owned(),
        })
    }
}

impl Mechanism for System {
    fn registration(spec: &ServiceSpec) -> Result<String, ServiceError> {
        Ok(render_unit(spec))
    }

    fn install(spec: &ServiceSpec) -> Result<InstallOutcome, ServiceError> {
        let unit = Self::registration(spec)?;
        let outcome = write_if_changed(&unit_path(&spec.name)?, &unit)?;
        if outcome != InstallOutcome::Unchanged {
            // Reloading changes no running service: it only rereads the unit files.
            checked("reloading systemd", &["daemon-reload"])?;
        }
        checked(
            "enabling the unit",
            &["enable", &format!("{}.service", spec.name)],
        )?;
        Ok(outcome)
    }

    fn uninstall(name: &str) -> Result<(), ServiceError> {
        let path = unit_path(name)?;
        if !path.is_file() {
            return Ok(());
        }
        let unit = format!("{name}.service");
        checked(
            "stopping and disabling the unit",
            &["disable", "--now", &unit],
        )?;
        std::fs::remove_file(&path).map_err(|source| ServiceError::File {
            action: "removed",
            source,
        })?;
        checked("reloading systemd", &["daemon-reload"])
    }

    fn start(name: &str) -> Result<(), ServiceError> {
        if !unit_path(name)?.is_file() {
            return Err(ServiceError::NotInstalled);
        }
        checked("starting the unit", &["start", &format!("{name}.service")])
    }

    fn stop(name: &str) -> Result<(), ServiceError> {
        if !unit_path(name)?.is_file() {
            return Err(ServiceError::NotInstalled);
        }
        checked("stopping the unit", &["stop", &format!("{name}.service")])?;
        // A unit that had failed before it was stopped can keep the `failed` state and its
        // result, which the status would then report as a failure of a service that was stopped
        // on purpose. Nothing to clear is not an error.
        let _ = systemctl(
            "clearing the failed state",
            &["reset-failed", &format!("{name}.service")],
        );
        Ok(())
    }

    fn hold(_name: &str) -> Result<bool, ServiceError> {
        // A program that ended because it was asked to is not started again.
        Ok(false)
    }

    fn registered(spec: &ServiceSpec) -> Result<Registration, ServiceError> {
        let expected = Self::registration(spec)?;
        let registered = std::fs::read_to_string(unit_path(&spec.name)?).ok();
        Ok(compare(&expected, registered.as_deref(), parse_program))
    }

    fn status(spec: &ServiceSpec) -> Result<ServiceStatus, ServiceError> {
        let registration = Self::registered(spec)?;
        if registration == Registration::NotInstalled {
            return Ok(ServiceStatus {
                registration,
                run: RunState::Stopped,
                program_exists: false,
            });
        }
        let program_exists = registered_program_exists(spec, &registration);
        let output = systemctl(
            "reading the unit state",
            &[
                "show",
                "-p",
                "ActiveState",
                "-p",
                "Result",
                &format!("{}.service", spec.name),
            ],
        )?;
        Ok(ServiceStatus {
            registration,
            run: parse_state(&output.stdout),
            program_exists,
        })
    }

    fn restart_self(name: &str) -> Result<(), ServiceError> {
        if !unit_path(name)?.is_file() {
            return Err(ServiceError::NotInstalled);
        }
        // Every start counts toward the start limit, which exists for failures. Clearing the
        // counter first keeps a deliberate restart from using up, or running into, the budget of
        // restarts after a failure. Nothing to clear is not an error.
        let _ = systemctl(
            "clearing the start counter",
            &["reset-failed", &format!("{name}.service")],
        );
        // One restart job inside systemd, queued without waiting: it outlives this process, which
        // belongs to the unit and ends with it. It is an explicit restart, so `Restart=on-failure`
        // does not see a failure.
        checked(
            "restarting the unit",
            &["--no-block", "restart", &format!("{name}.service")],
        )
    }

    fn replace_executable(target: &Path, new: &Path, keep_as: &Path) -> Result<(), ServiceError> {
        by_link::replace(target, new, keep_as)
    }

    fn restore_executable(target: &Path, kept: &Path) -> Result<(), ServiceError> {
        by_link::restore(target, kept)
    }
}
