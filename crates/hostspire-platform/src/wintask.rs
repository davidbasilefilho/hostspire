//! The Scheduled Task definition and the answers of its tools, as text. Kept apart from the
//! calls so that tests read them on any system.
//!
//! # Recovery
//!
//! `RestartOnFailure` does not cover a program that started and then died: the scheduler
//! documents it only as restarting "if the task fails for any reason" and a program killed after
//! it started was never restarted on a real machine. The definition therefore does not use it.
//! Two triggers start the task instead: one at logon, and one that fires every minute for ever
//! (a `Repetition` without `Duration` repeats indefinitely, and one minute is the shortest
//! interval the scheduler accepts). `MultipleInstancesPolicy` is `IgnoreNew`, so every firing
//! while the program runs is dropped, and the first one after it ended starts it again: a
//! program that died is back within a minute, and nothing runs twice.
//!
//! # Life cycle
//!
//! The task being enabled is the intent that the service runs. A new registration is disabled,
//! so installing only registers. `start` enables the task and runs it, `stop` disables it and ends
//! the instance, so a stopped service stays stopped even though the time trigger keeps firing,
//! and installing again keeps whichever state the task has. A task reports `Disabled` while an
//! instance that was running when it was disabled still runs, so whether it runs is read from
//! its instances, not from its state.
//!
//! # Revision
//!
//! The definition holds the revision of its template in `RegistrationInfo/Version`: a number
//! that changes when the template does. A task registered by an older version of the service
//! has another one (or none), is not current, and is registered again by the next install.

use crate::service::{RunState, ServiceSpec, xml_escape, xml_unescape};

/// `Priority` 7 is "below normal" in the Task Scheduler.
const PRIORITY: u8 = 7;

/// A time in the past, so that the repetition is already under way when the task is registered.
const REPETITION_START: &str = "2000-01-01T00:00:00";

/// The one-string `Arguments` of a task action: quoted where an argument has a space or a quote.
pub(crate) fn join_arguments(arguments: &[String]) -> String {
    arguments
        .iter()
        .map(|argument| {
            if !argument.is_empty() && !argument.contains([' ', '\t', '"']) {
                argument.clone()
            } else {
                format!("\"{}\"", argument.replace('"', "\\\""))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The task definition for `user`, written as `DOMAIN\name`, enabled or not. It carries the
/// revision of its template, which tells a registration written by another version of the
/// template from this one.
pub(crate) fn render_task(spec: &ServiceSpec, user: &str, enabled: bool) -> String {
    definition(spec, user, enabled, &template_revision())
}

/// A number that is the same for the same template and changes when the template does, whatever
/// the program, the user or the state: the hash (FNV-1a, written here so that it is the same on
/// every build) of the definition of a blank service. A task registered by an older version of
/// the service has another number, or none, and is registered again at the next install, so a
/// change to the definition (a trigger, a setting) reaches the machines that already have the
/// service without anyone remembering to bump a counter.
pub(crate) fn template_revision() -> String {
    let blank = ServiceSpec {
        name: String::new(),
        program: std::path::PathBuf::new(),
        arguments: Vec::new(),
        description: String::new(),
    };
    let mut hash: u32 = 0x811c_9dc5;
    for byte in definition(&blank, "", false, "").bytes() {
        hash = (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
    }
    hash.to_string()
}

/// Whether a registered definition was written from this version's template.
pub(crate) fn has_current_revision(xml: &str) -> bool {
    element(xml, "Version").is_some_and(|revision| revision == template_revision())
}

fn definition(spec: &ServiceSpec, user: &str, enabled: bool, revision: &str) -> String {
    let user = xml_escape(user);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n\
<Task version=\"1.4\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
  <RegistrationInfo><Version>{revision}</Version><Description>{description}</Description></RegistrationInfo>\n\
  <Triggers>\n\
    <LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger>\n\
    <TimeTrigger><Repetition><Interval>PT1M</Interval><StopAtDurationEnd>false</StopAtDurationEnd></Repetition><StartBoundary>{REPETITION_START}</StartBoundary><Enabled>true</Enabled></TimeTrigger>\n\
  </Triggers>\n\
  <Principals><Principal id=\"Author\"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>\n\
  <Settings>\n\
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n\
    <AllowHardTerminate>true</AllowHardTerminate>\n\
    <StartWhenAvailable>true</StartWhenAvailable>\n\
    <AllowStartOnDemand>true</AllowStartOnDemand>\n\
    <Enabled>{enabled}</Enabled>\n\
    <Hidden>false</Hidden>\n\
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n\
    <Priority>{PRIORITY}</Priority>\n\
  </Settings>\n\
  <Actions Context=\"Author\"><Exec><Command>{command}</Command><Arguments>{arguments}</Arguments></Exec></Actions>\n\
</Task>\n",
        description = xml_escape(&spec.description),
        command = xml_escape(&spec.program.to_string_lossy()),
        arguments = xml_escape(&join_arguments(&spec.arguments)),
    )
}

/// The text of the first `<tag>` element.
fn element(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{tag}>"))? + start;
    Some(xml_unescape(&xml[start..end]))
}

/// The program and arguments a registered task runs.
pub(crate) fn parse_action(xml: &str) -> Option<(String, String)> {
    let command = element(xml, "Command")?;
    let arguments = element(xml, "Arguments").unwrap_or_default();
    Some((command, arguments))
}

/// Whether the registered task is enabled, which is the task-wide `Enabled` of `Settings` (the
/// triggers have their own, which are earlier in the document). A definition that does not say
/// is enabled, as the schema defines.
pub(crate) fn is_enabled(xml: &str) -> bool {
    let settings = element(xml, "Settings").unwrap_or_default();
    element(&settings, "Enabled").is_none_or(|text| !text.trim().eq_ignore_ascii_case("false"))
}

/// `TASK_STATE_DISABLED` and `TASK_STATE_RUNNING` of the Task Scheduler.
const DISABLED: &str = "1";
const RUNNING: &str = "4";

/// Reads `<State> <LastTaskResult> <running instances>` as printed by the status script, the state
/// as the number that the scheduler gives it.
pub(crate) fn parse_state(text: &str) -> RunState {
    let mut words = text.split_whitespace();
    let state = words.next().unwrap_or_default();
    let result: i64 = words.next().and_then(|word| word.parse().ok()).unwrap_or(0);
    let running: u32 = words.next().and_then(|word| word.parse().ok()).unwrap_or(0);
    // A disabled task says so whether or not an instance still runs, and the instance of a task
    // that was just disabled does run until it is ended: the instances are what say.
    if state == RUNNING || running > 0 {
        return RunState::Running;
    }
    // A disabled task with no instance was stopped on purpose, whatever its last run said.
    if state == DISABLED {
        return RunState::Stopped;
    }
    // 0 is success; 0x4130x are the scheduler's informational codes (ready, running, disabled,
    // not yet run, no more runs, terminated by request).
    let informational = (0x41300..=0x4131F).contains(&result);
    if result == 0 || informational {
        RunState::Stopped
    } else {
        RunState::Failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> ServiceSpec {
        ServiceSpec {
            name: "hostspire".to_owned(),
            program: std::path::PathBuf::from(r"C:\Program Files\Host & Spire\hostspired.exe"),
            arguments: vec![
                "run".to_owned(),
                "two words".to_owned(),
                "q\"uote".to_owned(),
            ],
            description: "d".to_owned(),
        }
    }

    // Mistake caught: a stopped service read as a failure (or the reverse), which would make the
    // status ask the person to repair a service they stopped themselves.
    #[test]
    fn task_states_are_read_from_the_scheduler_text_and_code() {
        assert_eq!(parse_state("4 267009 1"), RunState::Running);
        assert_eq!(parse_state("3 0 0"), RunState::Stopped);
        // Terminated by `stop` is informational, not a failure; a real exit code is.
        assert_eq!(parse_state("3 267014 0"), RunState::Stopped);
        assert_eq!(parse_state("3 1 0"), RunState::Failed);
        // The scheduler gives the code of a program that Windows ended as a negative number.
        assert_eq!(parse_state("3 -1073741510 0"), RunState::Failed);
        // Stopped on purpose, whatever the last run said; and never run is not a failure.
        assert_eq!(parse_state("1 1 0"), RunState::Stopped);
        assert_eq!(parse_state("1 267011 0"), RunState::Stopped);
    }

    // Mistake caught: a task that was disabled while its instance still runs read as stopped,
    // so that `stop` skipped ending it and `start` ran a second one.
    #[test]
    fn a_disabled_task_whose_instance_still_runs_is_running() {
        assert_eq!(parse_state("1 267009 1"), RunState::Running);
        assert_eq!(parse_state("3 0 1"), RunState::Running);
    }

    // Mistake caught: a registration written by an older template kept for ever because its
    // program and arguments are the same, so that a change to the triggers or the settings never
    // reached a machine that had the service already.
    #[test]
    fn a_registration_from_another_template_is_not_current() {
        let current = render_task(&spec(), "u", true);
        assert!(has_current_revision(&current));
        let revision = template_revision();
        assert!(revision.chars().all(|c| c.is_ascii_digit()));
        // Written before there was a revision.
        let before = current.replace(&format!("<Version>{revision}</Version>"), "");
        assert!(!has_current_revision(&before));
        // Written by a template that was not this one.
        let other = current.replace(
            &format!("<Version>{revision}</Version>"),
            "<Version>1</Version>",
        );
        assert!(!has_current_revision(&other));
        // The revision does not depend on who the task is for or whether it is enabled.
        assert_eq!(
            template_revision(),
            render_task(&spec(), "someone else", false)
                .split("<Version>")
                .nth(1)
                .and_then(|rest| rest.split("</Version>").next())
                .expect("a revision")
        );
    }

    // Mistake caught: the program or its arguments changing on the way through the registration,
    // which would make a current registration look stale or run the wrong command.
    #[test]
    fn the_registered_action_is_read_back_exactly_as_written() {
        let spec = spec();
        let xml = render_task(&spec, r"PC\person", true);
        let (program, arguments) = parse_action(&xml).expect("an action");
        assert_eq!(program, r"C:\Program Files\Host & Spire\hostspired.exe");
        assert_eq!(arguments, join_arguments(&spec.arguments));
        assert_eq!(arguments, "run \"two words\" \"q\\\"uote\"");
    }

    // Mistake caught: installing again re-registering a started service as stopped (or a
    // stopped one as started), or the enabled flag of a trigger being read for the task's.
    #[test]
    fn the_enabled_state_survives_the_registration_text() {
        let spec = spec();
        assert!(is_enabled(&render_task(&spec, "u", true)));
        assert!(!is_enabled(&render_task(&spec, "u", false)));
        // The triggers say `true` first; only the task-wide setting counts.
        assert!(!is_enabled(
            "<Task><Triggers><TimeTrigger><Enabled>true</Enabled></TimeTrigger></Triggers>\
             <Settings><Enabled>false</Enabled></Settings></Task>"
        ));
        assert!(is_enabled(
            "<Task><Settings><Hidden>false</Hidden></Settings></Task>"
        ));
    }

    // Mistake caught: a definition that restarts nothing after a crash (only the scheduler's
    // restart-on-failure, which does not cover a program that started and died), or that starts a
    // second copy every minute, that ends the running one at each firing or after the three days
    // that Windows gives a task by default, or that runs with the rights of an administrator.
    #[test]
    fn the_task_starts_at_logon_and_every_minute_without_running_twice() {
        let xml = render_task(&spec(), "u", true);
        assert!(xml.contains("<LogonTrigger>"));
        assert!(xml.contains("<TimeTrigger>"));
        assert!(xml.contains("<Interval>PT1M</Interval>"));
        assert!(
            !xml.contains("<Duration>"),
            "a repetition without a duration never ends"
        );
        assert!(xml.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert!(!xml.contains("RestartOnFailure"));
    }
}
