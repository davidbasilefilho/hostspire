//! The Windows Event Log, read through `wevtutil` with its XML output; no elevation is needed
//! for the System and Application logs.

use std::time::Duration;

use time::OffsetDateTime;

use crate::command;
use crate::events::EventRead;
use crate::types::Diagnostic;
use crate::wevt;

const TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn events(since: OffsetDateTime, limit: usize) -> EventRead {
    let mut read = EventRead::default();
    let Some(directory) = super::system::system_directory() else {
        read.diagnostics.push(Diagnostic {
            source: "events",
            reason: "the Windows system directory could not be determined".to_owned(),
        });
        return read;
    };
    let program = directory.join("wevtutil.exe");
    // The query compares with "greater than", so start a millisecond earlier to include `since`.
    let from = since - time::Duration::milliseconds(1);
    for log in wevt::LOGS {
        let query = format!("/q:{}", wevt::query(log, from));
        let count = format!("/c:{limit}");
        let result = command::run(
            &program,
            &["qe", log, &query, "/f:xml", "/rd:false", &count],
            TIMEOUT,
        );
        match result {
            Ok(output) if output.success => {
                let events = wevt::parse(log, &output.stdout);
                // As many records as were asked for: the log may hold more after the last one.
                if output.stdout.matches("</Event>").count() >= limit
                    && let Some(last) = events.last()
                {
                    read.cut_at(last.at);
                }
                read.events.extend(events);
            }
            Ok(output) => read.diagnostics.push(Diagnostic {
                source: "events",
                reason: format!(
                    "the {log} log could not be read: {}",
                    output
                        .stderr
                        .lines()
                        .next()
                        .unwrap_or("access denied or log missing")
                        .trim()
                ),
            }),
            Err(reason) => read.diagnostics.push(Diagnostic {
                source: "events",
                reason,
            }),
        }
    }
    read.events.sort_by_key(|event| event.at);
    read
}
