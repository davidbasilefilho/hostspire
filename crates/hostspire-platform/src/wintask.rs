//! The Scheduled Task definition and the answers of its tools, as text. Kept apart from the
//! calls so that tests read them on any system.
//!
//! The Task Scheduler cannot restart a task sooner than a minute after a failure, so the restart
//! delay is 1 minute (3 restarts at most) instead of 30 seconds, and the 10-minute window of the
//! restart limit is not expressible.

use crate::service::{RunState, ServiceSpec, xml_escape, xml_unescape};

/// `Priority` 7 is "below normal" in the Task Scheduler.
const PRIORITY: u8 = 7;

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

/// The task definition for `user`, written as `DOMAIN\name`.
pub(crate) fn render_task(spec: &ServiceSpec, user: &str) -> String {
    let user = xml_escape(user);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n\
<Task version=\"1.4\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
  <RegistrationInfo><Description>{description}</Description></RegistrationInfo>\n\
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>\n\
  <Principals><Principal id=\"Author\"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>\n\
  <Settings>\n\
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n\
    <AllowHardTerminate>true</AllowHardTerminate>\n\
    <StartWhenAvailable>true</StartWhenAvailable>\n\
    <AllowStartOnDemand>true</AllowStartOnDemand>\n\
    <Enabled>true</Enabled>\n\
    <Hidden>false</Hidden>\n\
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n\
    <Priority>{PRIORITY}</Priority>\n\
    <RestartOnFailure><Interval>PT1M</Interval><Count>3</Count></RestartOnFailure>\n\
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

/// Reads `<State> <LastTaskResult>` as printed by the status script.
pub(crate) fn parse_state(text: &str) -> RunState {
    let mut words = text.split_whitespace();
    let state = words.next().unwrap_or_default();
    let result: i64 = words.next().and_then(|word| word.parse().ok()).unwrap_or(0);
    if state.eq_ignore_ascii_case("Running") {
        return RunState::Running;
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

    #[test]
    fn task_states_are_read_from_the_scheduler_text_and_code() {
        assert_eq!(parse_state("Running 267009"), RunState::Running);
        assert_eq!(parse_state("Ready 0"), RunState::Stopped);
        // Terminated by `stop` is informational, not a failure; a real exit code is.
        assert_eq!(parse_state("Ready 267014"), RunState::Stopped);
        assert_eq!(parse_state("Ready 1"), RunState::Failed);
    }

    #[test]
    fn the_registered_action_is_read_back_exactly_as_written() {
        let spec = ServiceSpec {
            name: "hostspire".to_owned(),
            program: std::path::PathBuf::from(r"C:\Program Files\Host & Spire\hostspired.exe"),
            arguments: vec!["run".to_owned(), "two words".to_owned(), "q\"uote".to_owned()],
            description: "d".to_owned(),
        };
        let xml = render_task(&spec, r"PC\person");
        let (program, arguments) = parse_action(&xml).expect("an action");
        assert_eq!(program, r"C:\Program Files\Host & Spire\hostspired.exe");
        assert_eq!(arguments, join_arguments(&spec.arguments));
        assert_eq!(arguments, "run \"two words\" \"q\\\"uote\"");
    }
}
