//! Parsing and classification of Windows Event Log records in the XML form `wevtutil` prints.
//!
//! Summaries are built from structured fields (provider, event id, application and module names,
//! codes), never from the free-text message, which can hold paths and user names.

use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

use crate::events::{EventClass, Level, RawEvent};

/// The logs that are read and the providers that matter in each.
pub(crate) const LOGS: &[&str] = &["System", "Application"];

/// The part of a query that selects the events of interest in one log.
fn selection(log: &str) -> &'static str {
    match log {
        "System" => {
            "(Provider[@Name='Microsoft-Windows-WHEA-Logger']) \
             or (Provider[@Name='Microsoft-Windows-Kernel-Power'] and EventID=41) \
             or (Provider[@Name='Microsoft-Windows-WER-SystemErrorReporting'] and EventID=1001) \
             or (Provider[@Name='Display'] and EventID=4101) \
             or (Provider[@Name='Microsoft-Windows-Resource-Exhaustion-Detector'] and EventID=2004) \
             or (Provider[@Name='disk'] and (EventID=7 or EventID=11 or EventID=15 or EventID=51 or EventID=52 or EventID=153)) \
             or (Provider[@Name='Ntfs'] and (EventID=55 or EventID=98))"
        }
        _ => {
            "(Provider[@Name='Application Error'] and EventID=1000) \
             or (Provider[@Name='Application Hang'] and EventID=1002)"
        }
    }
}

/// The XPath query for the events of one log at or after `since`.
pub(crate) fn query(log: &str, since: OffsetDateTime) -> String {
    let since = since.to_offset(UtcOffset::UTC);
    let stamp = since
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned());
    format!(
        "*[System[TimeCreated[@SystemTime>='{stamp}'] and ({})]]",
        selection(log)
    )
}

fn decode(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The value of `name` on the first `<tag ...>` in `xml`, with either quote style.
fn attribute(xml: &str, tag: &str, name: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = xml.find(&open)?;
    let rest = &xml[start + open.len()..];
    // The character after the tag name must end the name, so `<Data` is not found in `<Database`.
    if !rest.starts_with([' ', '>', '/', '\t', '\r', '\n']) {
        return None;
    }
    let end = rest.find('>')?;
    let head = &rest[..end];
    let key = format!("{name}=");
    let at = head.find(&key)?;
    let quoted = &head[at + key.len()..];
    let quote = quoted.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let value = &quoted[1..];
    let stop = value.find(quote)?;
    Some(decode(&value[..stop]))
}

/// The text inside the first `<tag>...</tag>`.
fn element(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{tag}>"))? + start;
    Some(decode(xml[start..end].trim()))
}

/// The `<Data>` values of the record in order, with the names they carry.
fn data(xml: &str) -> Vec<(Option<String>, String)> {
    let mut values = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Data") {
        let tail = &rest[start + 5..];
        if !tail.starts_with([' ', '>', '/']) {
            rest = tail;
            continue;
        }
        let Some(head_end) = tail.find('>') else {
            break;
        };
        let head = &tail[..head_end];
        if head.ends_with('/') {
            values.push((attribute(&rest[start..], "Data", "Name"), String::new()));
            rest = &tail[head_end + 1..];
            continue;
        }
        let body = &tail[head_end + 1..];
        let Some(close) = body.find("</Data>") else {
            break;
        };
        values.push((
            attribute(&rest[start..], "Data", "Name"),
            decode(body[..close].trim()),
        ));
        rest = &body[close + 7..];
    }
    values
}

fn base_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Keeps only characters that can appear in a code, a module or a driver name.
fn token(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
        .take(64)
        .collect()
}

/// Parses every `<Event>` record in the output of `wevtutil qe /f:xml` and keeps those that
/// matter. `log` names the log they were read from.
pub(crate) fn parse(log: &str, xml: &str) -> Vec<RawEvent> {
    let mut events = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Event") {
        let after = &rest[start..];
        let Some(end) = after.find("</Event>") else {
            break;
        };
        let record = &after[..end + 8];
        rest = &after[end + 8..];
        if let Some(event) = classify(log, record) {
            events.push(event);
        }
    }
    events.sort_by_key(|event| event.at);
    events
}

fn classify(log: &str, record: &str) -> Option<RawEvent> {
    let provider = attribute(record, "Provider", "Name")?;
    let id: u32 = element(record, "EventID")
        .or_else(|| {
            // `<EventID Qualifiers='16384'>41</EventID>`
            let start = record.find("<EventID")?;
            let body = &record[start..];
            let open_end = body.find('>')? + 1;
            let close = body.find("</EventID>")?;
            Some(body[open_end..close].trim().to_owned())
        })?
        .parse()
        .ok()?;
    let at = attribute(record, "TimeCreated", "SystemTime")
        .and_then(|stamp| OffsetDateTime::parse(&stamp, &Rfc3339).ok())?;
    let record_id = element(record, "EventRecordID")?;
    let values = data(record);
    let positional = |index: usize| values.get(index).map(|(_, value)| value.as_str());
    let source = format!("{log}/{provider} {id}");

    let (class, level, detail, executable) = match (provider.as_str(), id) {
        ("Microsoft-Windows-WHEA-Logger", _) => (
            EventClass::HardwareError,
            Level::Error,
            format!("WHEA hardware error, event {id}"),
            None,
        ),
        ("Microsoft-Windows-Kernel-Power", 41) => (
            EventClass::UncleanShutdown,
            Level::Critical,
            "The system restarted without shutting down cleanly".to_owned(),
            None,
        ),
        ("Microsoft-Windows-WER-SystemErrorReporting", 1001) => {
            let code = positional(0)
                .and_then(|text| text.split_whitespace().next())
                .map(token)
                .filter(|code| !code.is_empty());
            (
                EventClass::SystemCrash,
                Level::Critical,
                match code {
                    Some(code) => format!("Bug check {code}"),
                    None => "Bug check".to_owned(),
                },
                None,
            )
        }
        ("Display", 4101) => {
            let driver =
                positional(0).map(|text| token(text.trim_start_matches("Display driver ")));
            (
                EventClass::GpuReset,
                Level::Warning,
                match driver.filter(|driver| !driver.is_empty()) {
                    Some(driver) => {
                        format!("Display driver {driver} stopped responding and recovered")
                    }
                    None => "Display driver stopped responding and recovered".to_owned(),
                },
                None,
            )
        }
        ("Microsoft-Windows-Resource-Exhaustion-Detector", 2004) => (
            EventClass::OutOfMemory,
            Level::Warning,
            "Windows diagnosed a low virtual memory condition".to_owned(),
            None,
        ),
        ("disk" | "Ntfs", _) => (
            EventClass::DiskError,
            if provider == "Ntfs" {
                Level::Error
            } else {
                Level::Warning
            },
            format!("{provider} reported a disk problem, event {id}"),
            None,
        ),
        ("Application Error", 1000) => {
            let application = positional(0).map(|name| token(base_name(name)));
            let module = positional(3).map(|name| token(base_name(name)));
            let exception = positional(6).map(token);
            let mut detail = format!(
                "{} crashed",
                application.as_deref().unwrap_or("An application")
            );
            if let Some(module) = module.filter(|module| !module.is_empty()) {
                detail.push_str(&format!(" in {module}"));
            }
            if let Some(code) = exception.filter(|code| !code.is_empty()) {
                detail.push_str(&format!(" ({code})"));
            }
            (
                EventClass::AppCrash,
                Level::Error,
                detail,
                application.filter(|name| !name.is_empty()),
            )
        }
        ("Application Hang", 1002) => {
            let application = positional(0).map(|name| token(base_name(name)));
            (
                EventClass::AppHang,
                Level::Warning,
                format!(
                    "{} stopped responding",
                    application.as_deref().unwrap_or("An application")
                ),
                application.filter(|name| !name.is_empty()),
            )
        }
        _ => return None,
    };
    Some(RawEvent {
        id: format!("{log}/{record_id}"),
        at,
        class,
        level,
        source,
        detail,
        executable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn record(
        provider: &str,
        id: u32,
        record_id: u32,
        time: &str,
        data: &[(&str, &str)],
    ) -> String {
        let data: String = data
            .iter()
            .map(|(name, value)| {
                if name.is_empty() {
                    format!("<Data>{value}</Data>")
                } else {
                    format!("<Data Name='{name}'>{value}</Data>")
                }
            })
            .collect();
        format!(
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System>\
             <Provider Name='{provider}' Guid='{{x}}'/><EventID Qualifiers='16384'>{id}</EventID>\
             <TimeCreated SystemTime='{time}'/><EventRecordID>{record_id}</EventRecordID>\
             <Computer>HOST-PC.example.local</Computer></System><EventData>{data}</EventData></Event>"
        )
    }

    // Mistake caught: a time written in the local offset (the log compares the text, so events
    // would be missed or repeated), or the providers of one log asked of the other.
    #[test]
    fn the_query_asks_for_utc_time_and_the_providers_of_its_log() {
        let since = OffsetDateTime::parse("2025-03-01T10:00:00+02:00", &Rfc3339).expect("a time");
        let system = query("System", since);
        assert!(
            system.contains("@SystemTime>='2025-03-01T08:00:00Z'"),
            "{system}"
        );
        assert!(system.contains("Kernel-Power"));
        assert!(!system.contains("Application Error"));
        let application = query("Application", since);
        assert!(application.contains("Application Error"));
        assert!(!application.contains("Kernel-Power"));
        assert!(
            LOGS.iter()
                .all(|log| query(log, since).contains("Provider[@Name="))
        );
    }

    #[test]
    fn known_events_are_classified_oldest_first_with_stable_ids_and_no_paths_or_names() {
        let xml = [
            record(
                "Application Error",
                1000,
                10,
                "2026-12-11T19:05:04.7496784Z",
                &[
                    ("", r"C:\Users\alice\Games\ExampleGame.exe"),
                    ("", "1.0"),
                    ("", "x"),
                    ("", r"C:\Windows\System32\ntdll.dll"),
                    ("", "1"),
                    ("", "2"),
                    ("", "c0000374"),
                ],
            ),
            record(
                "Microsoft-Windows-Kernel-Power",
                41,
                7,
                "2026-12-10T03:26:12Z",
                &[("BugcheckCode", "0")],
            ),
            record(
                "Microsoft-Windows-WER-SystemErrorReporting",
                1001,
                8,
                "2026-12-10T03:30:00Z",
                &[(
                    "",
                    "0x00000133 (0x1, 0x2). A dump was saved in: C:\\Users\\alice\\x.dmp",
                )],
            ),
            record(
                "Display",
                4101,
                9,
                "2026-12-10T04:00:00Z",
                &[("", "amdkmdag")],
            ),
            record(
                "Application Hang",
                1002,
                11,
                "2026-12-11T20:00:00Z",
                &[("", r"C:\Users\alice\app\Editor.exe")],
            ),
            record("Some-Other-Provider", 1, 12, "2026-12-11T20:00:00Z", &[]),
        ]
        .concat();
        let events = parse("System", &xml);
        let classes: Vec<_> = events.iter().map(|event| event.class).collect();
        assert_eq!(
            classes,
            [
                EventClass::UncleanShutdown,
                EventClass::SystemCrash,
                EventClass::GpuReset,
                EventClass::AppCrash,
                EventClass::AppHang
            ]
        );
        assert_eq!(events[0].id, "System/7");
        assert_eq!(events[3].executable.as_deref(), Some("ExampleGame.exe"));
        assert_eq!(
            events[3].detail,
            "ExampleGame.exe crashed in ntdll.dll (c0000374)"
        );
        assert_eq!(events[1].detail, "Bug check 0x00000133");
        let all = format!("{events:?}");
        for private in ["alice", "HOST-PC", "Users", ".dmp"] {
            assert!(!all.contains(private), "{private} leaked");
        }
    }

    proptest! {
        #[test]
        #[cfg_attr(miri, ignore)]
        fn damaged_xml_never_panics(text in "\\PC{0,400}") {
            let _ = parse("System", &text);
            let _ = parse("Application", &format!("<Event>{text}</Event>"));
        }
    }
}
