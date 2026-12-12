//! Stability events: what the system logs say, what the service notices itself, and where to
//! resume reading.
//!
//! Every event has a key that is the same each time the same log entry is read, so reading a log
//! again never duplicates an event. A [`Cursor`] says how far the logs were read; reading
//! resumes a little before it (logs are written after the fact) and drops what was already
//! seen. The text of an entry passes through the [`Redactor`] before it leaves.

use std::collections::HashSet;

use crate::model::{Event, EventKind, Severity};
use hostspire_platform::{EventClass, EventRead, Level, RawEvent};
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

use crate::collect::privacy::Redactor;
use crate::collect::report::SourceReport;

/// The source of events the service derives itself from its heartbeat.
const HEARTBEAT: &str = "heartbeat";
/// Two boot times this close are the same boot: the system derives them from the uptime, which
/// is not read at the same instant each time.
const SAME_BOOT_SECONDS: f64 = 90.0;
/// How long after the last heartbeat a logged unclean shutdown still describes the same event.
const SAME_SHUTDOWN_SECONDS: f64 = 86_400.0;

/// The way to read the system logs, which a fixture replaces.
pub trait EventSource {
    /// The events at or after `since`, oldest first, at most `limit` for each log.
    fn read(&self, since: OffsetDateTime, limit: usize) -> EventRead;
}

/// The logs of this machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemLogs;

impl EventSource for SystemLogs {
    fn read(&self, since: OffsetDateTime, limit: usize) -> EventRead {
        hostspire_platform::read_events(since, limit)
    }
}

/// How the logs are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StabilityConfig {
    /// The most entries read from one log at a time. The default is 500.
    pub limit: usize,
    /// How far before the cursor reading starts again, in seconds, because logs are written
    /// after the fact. The default is 10 minutes.
    pub overlap_seconds: i64,
    /// How far back the first reading goes, in seconds. The default is 7 days.
    pub first_lookback_seconds: i64,
}

impl Default for StabilityConfig {
    fn default() -> Self {
        StabilityConfig {
            limit: 500,
            overlap_seconds: 600,
            first_lookback_seconds: 7 * 86_400,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Seen {
    key: String,
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
}

/// How far the logs were read, and the events already seen near that point. Store it as JSON
/// between runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    #[serde(
        with = "time::serde::rfc3339::option",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    seen: Vec<Seen>,
    /// The last reading was cut short by the limit, so the next one goes on from the cursor.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    behind: bool,
}

/// A cursor that could not be read back.
#[derive(Debug, thiserror::Error)]
pub enum CursorError {
    /// The text is not a cursor.
    #[error("the stability cursor is damaged")]
    Damaged(#[from] serde_json::Error),
}

impl Cursor {
    /// A cursor at the start: the first reading looks back as far as the configuration says.
    #[must_use]
    pub fn new() -> Cursor {
        Cursor::default()
    }

    /// How far the logs were read, when they were.
    #[must_use]
    pub fn position(&self) -> Option<OffsetDateTime> {
        self.at
    }

    /// The cursor as JSON, to store.
    ///
    /// # Errors
    ///
    /// Returns an error when the cursor cannot be written, which does not happen for a cursor
    /// made by this module.
    pub fn to_json(&self) -> Result<String, CursorError> {
        Ok(serde_json::to_string(self)?)
    }

    /// A cursor read back from JSON.
    ///
    /// # Errors
    ///
    /// Returns [`CursorError::Damaged`] when `text` is not a cursor. Reading then starts again
    /// from the beginning, which repeats events but loses none; the keys make the repeats
    /// harmless to a store that deduplicates.
    pub fn from_json(text: &str) -> Result<Cursor, CursorError> {
        Ok(serde_json::from_str(text)?)
    }
}

/// What a reading of the logs found.
#[derive(Debug, Clone, PartialEq)]
pub struct StabilityRead {
    /// The events not seen before, oldest first.
    pub events: Vec<Event>,
    /// Where to resume.
    pub cursor: Cursor,
    /// Which logs work and which do not, and why.
    pub report: SourceReport,
}

/// Reads the system logs into events and remembers how far it got.
#[derive(Debug, Clone)]
pub struct StabilityReader<S = SystemLogs> {
    source: S,
    redactor: Redactor,
    config: StabilityConfig,
}

impl StabilityReader<SystemLogs> {
    /// A reader of the logs of this machine.
    #[must_use]
    pub fn new(redactor: Redactor, config: StabilityConfig) -> StabilityReader<SystemLogs> {
        StabilityReader::with_source(SystemLogs, redactor, config)
    }
}

impl<S: EventSource> StabilityReader<S> {
    /// A reader of `source`.
    #[must_use]
    pub fn with_source(
        source: S,
        redactor: Redactor,
        config: StabilityConfig,
    ) -> StabilityReader<S> {
        StabilityReader {
            source,
            redactor,
            config,
        }
    }

    /// Reads what happened since `cursor` and returns the events not seen before, with the
    /// cursor to resume from.
    ///
    /// Reading starts `overlap` before the cursor. When a log holds more than the limit, the cursor
    /// advances only to the moment up to which every log was read, and the next reading goes on
    /// from there, without going back, until all of them are read to the end. Otherwise the cursor
    /// advances to `now` less the overlap.
    #[must_use]
    pub fn read(&self, cursor: &Cursor, now: OffsetDateTime) -> StabilityRead {
        let overlap = Duration::seconds(self.config.overlap_seconds);
        let since = match cursor.at {
            // Behind: the last reading was cut short, so go on from where it stopped.
            Some(at) if cursor.behind => at,
            Some(at) => at - overlap,
            None => now - Duration::seconds(self.config.first_lookback_seconds),
        };
        let raw = self.source.read(since, self.config.limit);

        let mut known: HashSet<String> = cursor.seen.iter().map(|seen| seen.key.clone()).collect();
        let mut events = Vec::new();
        let mut fresh = Vec::new();
        let mut newest = cursor.at;
        for entry in &raw.events {
            newest = Some(newest.map_or(entry.at, |at| at.max(entry.at)));
            let event = self.event(entry);
            if known.insert(event.key.clone()) {
                fresh.push(Seen {
                    key: event.key.clone(),
                    at: event.at,
                });
                events.push(event);
            }
        }
        events.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.key.cmp(&b.key)));

        let floor = now - overlap;
        let at = match raw.complete_until {
            Some(end) if end > since => Some(end),
            // More entries than the limit carry one moment, and asking again would return the same
            // ones for ever. The rest of that moment is given up, and nothing after it.
            Some(_) => Some(since + Duration::milliseconds(1)),
            None => Some(newest.map_or(floor, |newest| newest.max(floor))),
        };
        let keep_from = at.map_or(since, |at| at - overlap);
        let seen: Vec<Seen> = cursor
            .seen
            .iter()
            .cloned()
            .chain(fresh)
            .filter(|seen| seen.at >= keep_from)
            .collect();

        let mut report = SourceReport::default();
        report.note_diagnostics("events", &raw.diagnostics, &self.redactor);
        StabilityRead {
            events,
            cursor: Cursor {
                at,
                seen,
                behind: raw.complete_until.is_some(),
            },
            report,
        }
    }

    fn event(&self, raw: &RawEvent) -> Event {
        Event {
            key: key_of(raw),
            at: raw.at,
            kind: kind_of(raw.class),
            severity: severity_of(raw.level),
            source: self.redactor.names(&raw.source),
            summary: self.redactor.text(&raw.detail),
            // Only the file name: a path says where the person keeps things.
            executable: raw.executable.as_deref().map(|name| {
                self.redactor
                    .names(name.rsplit(['/', '\\']).next().unwrap_or(name))
            }),
            session: None,
        }
    }
}

fn kind_of(class: EventClass) -> EventKind {
    match class {
        EventClass::UncleanShutdown => EventKind::UncleanShutdown,
        EventClass::SystemCrash => EventKind::SystemCrash,
        EventClass::HardwareError => EventKind::HardwareError,
        EventClass::GpuReset => EventKind::GpuReset,
        EventClass::DiskError => EventKind::DiskError,
        EventClass::OutOfMemory => EventKind::OutOfMemory,
        EventClass::AppCrash => EventKind::AppCrash,
        EventClass::AppHang => EventKind::AppHang,
    }
}

fn severity_of(level: Level) -> Severity {
    match level {
        Level::Info => Severity::Info,
        Level::Warning => Severity::Warning,
        Level::Error => Severity::Error,
        Level::Critical => Severity::Critical,
    }
}

fn class_name(class: EventClass) -> &'static str {
    match class {
        EventClass::UncleanShutdown => "unclean-shutdown",
        EventClass::SystemCrash => "system-crash",
        EventClass::HardwareError => "hardware-error",
        EventClass::GpuReset => "gpu-reset",
        EventClass::DiskError => "disk-error",
        EventClass::OutOfMemory => "out-of-memory",
        EventClass::AppCrash => "app-crash",
        EventClass::AppHang => "app-hang",
    }
}

/// The key of a log entry: its kind and a hash of the log it came from and its identifier in
/// that log. The same entry has the same key on every run and every build, and the key reveals
/// nothing of the entry (FNV-1a, which needs no random state).
fn key_of(raw: &RawEvent) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in raw.source.bytes().chain([0]).chain(raw.id.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{}-{hash:016x}", class_name(raw.class))
}

/// The state of the service at its last heartbeat, which tells at the next start how the last
/// run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heartbeat {
    /// When the service last said it was alive.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// When the machine had booted, when known.
    #[serde(
        with = "time::serde::rfc3339::option",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub boot: Option<OffsetDateTime>,
    /// Whether the service stopped in an orderly way.
    pub clean: bool,
}

impl Heartbeat {
    /// A heartbeat of a service that is running.
    #[must_use]
    pub fn running(at: OffsetDateTime, boot: Option<OffsetDateTime>) -> Heartbeat {
        Heartbeat {
            at,
            boot,
            clean: false,
        }
    }

    /// The last heartbeat of a service that stops in an orderly way, which includes a shutdown
    /// of the machine that the service was told about.
    #[must_use]
    pub fn stopped(at: OffsetDateTime, boot: Option<OffsetDateTime>) -> Heartbeat {
        Heartbeat {
            at,
            boot,
            clean: true,
        }
    }
}

/// How the previous run ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Startup {
    /// There is no earlier run.
    First,
    /// The service stopped in an orderly way.
    CleanStop,
    /// The service ended without saying so but the machine kept running: the service was
    /// killed or crashed.
    ServiceKilled,
    /// The machine went down without a clean shutdown, with the event that records it.
    MachineDown(Event),
    /// The service ended without saying so and it cannot be told whether the machine went down,
    /// because a boot time is unknown.
    Unknown,
}

/// How the run recorded by `previous` ended, given the boot time of the machine now.
///
/// A service that was killed leaves the same trace as a machine that lost power, except that the
/// machine kept its boot time.
#[must_use]
pub fn startup(previous: Option<&Heartbeat>, boot: Option<OffsetDateTime>) -> Startup {
    let Some(previous) = previous else {
        return Startup::First;
    };
    if previous.clean {
        return Startup::CleanStop;
    }
    match (previous.boot, boot) {
        (Some(then), Some(now)) => {
            if (then - now).as_seconds_f64().abs() <= SAME_BOOT_SECONDS {
                Startup::ServiceKilled
            } else {
                Startup::MachineDown(Event {
                    key: format!(
                        "unclean-shutdown-heartbeat-{}",
                        previous.at.unix_timestamp()
                    ),
                    at: previous.at,
                    kind: EventKind::UncleanShutdown,
                    severity: Severity::Critical,
                    source: HEARTBEAT.to_owned(),
                    summary: "The machine went down without a clean shutdown.".to_owned(),
                    executable: None,
                    session: None,
                })
            }
        }
        _ => Startup::Unknown,
    }
}

/// Removes the unclean shutdown that the service derived from its heartbeat when the system log
/// recorded the same one, so that one shutdown is one event.
pub fn drop_duplicate_shutdowns(events: &mut Vec<Event>) {
    let logged: Vec<OffsetDateTime> = events
        .iter()
        .filter(|event| event.kind == EventKind::UncleanShutdown && event.source != HEARTBEAT)
        .map(|event| event.at)
        .collect();
    events.retain(|event| {
        let derived = event.kind == EventKind::UncleanShutdown && event.source == HEARTBEAT;
        !(derived
            && logged.iter().any(|at| {
                let after = (*at - event.at).as_seconds_f64();
                (0.0..=SAME_SHUTDOWN_SECONDS).contains(&after)
            }))
    });
}

/// A marker the person leaves in the history, such as `Curve Optimizer -5`, so that a change can
/// be judged by before and after. The text is the person's own; only the names of the user and
/// of the machine are removed from it.
#[must_use]
pub fn marker(text: &str, at: OffsetDateTime, redactor: &Redactor) -> Event {
    let text = redactor.names(text.trim());
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    Event {
        key: format!("marker-{}-{hash:016x}", at.unix_timestamp()),
        at,
        kind: EventKind::Marker,
        severity: Severity::Info,
        source: "marker".to_owned(),
        summary: text,
        executable: None,
        session: None,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use hostspire_platform::Diagnostic;

    use super::*;

    fn at(seconds: i64) -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH + Duration::seconds(seconds)
    }

    fn raw(id: &str, seconds: i64, class: EventClass) -> RawEvent {
        RawEvent {
            id: id.to_owned(),
            at: at(seconds),
            class,
            level: Level::Error,
            source: "System/Example-Provider 1".to_owned(),
            detail: format!("entry {id}"),
            executable: None,
        }
    }

    /// Logs that each return, oldest first, the entries at or after the time asked for, at most the
    /// limit, and remember what they were asked. The source of an entry names its log.
    struct Log {
        entries: RefCell<Vec<RawEvent>>,
        asked: RefCell<Vec<OffsetDateTime>>,
        diagnostics: Vec<Diagnostic>,
    }

    impl Log {
        fn new(entries: Vec<RawEvent>) -> Log {
            Log {
                entries: RefCell::new(entries),
                asked: RefCell::new(Vec::new()),
                diagnostics: Vec::new(),
            }
        }
    }

    impl EventSource for &Log {
        fn read(&self, since: OffsetDateTime, limit: usize) -> EventRead {
            self.asked.borrow_mut().push(since);
            let mut logs: BTreeMap<String, Vec<RawEvent>> = BTreeMap::new();
            for entry in self.entries.borrow().iter().filter(|e| e.at >= since) {
                logs.entry(entry.source.clone())
                    .or_default()
                    .push(entry.clone());
            }
            let mut read = EventRead {
                diagnostics: self.diagnostics.clone(),
                ..EventRead::default()
            };
            for mut entries in logs.into_values() {
                entries.sort_by_key(|entry| entry.at);
                if entries.len() >= limit {
                    entries.truncate(limit);
                    let last = entries.last().map(|entry| entry.at);
                    read.complete_until = [read.complete_until, last].into_iter().flatten().min();
                }
                read.events.extend(entries);
            }
            read.events.sort_by_key(|entry| entry.at);
            read
        }
    }

    fn reader(log: &Log, limit: usize) -> StabilityReader<&Log> {
        StabilityReader::with_source(
            log,
            Redactor::default(),
            StabilityConfig {
                limit,
                overlap_seconds: 600,
                first_lookback_seconds: 86_400,
            },
        )
    }

    // Mistake caught: reading a log again, as the overlap makes it do, duplicating its events;
    // events that arrive late (written after the cursor passed their time) being lost; or the
    // first reading not looking back.
    #[test]
    fn rereading_never_duplicates_and_late_entries_are_still_found() {
        let log = Log::new(vec![
            raw("a", 1_000, EventClass::AppCrash),
            raw("b", 2_000, EventClass::GpuReset),
        ]);
        let reader = reader(&log, 100);
        let first = reader.read(&Cursor::new(), at(3_000));
        assert_eq!(first.events.len(), 2);
        assert_eq!(
            *log.asked.borrow().last().expect("asked"),
            at(3_000 - 86_400)
        );

        // Nothing new: the overlap returns both entries again and none is reported.
        let second = reader.read(&first.cursor, at(3_100));
        assert!(second.events.is_empty());
        assert_eq!(*log.asked.borrow().last().expect("asked"), at(2_400 - 600));

        // An entry stamped before the cursor but written after it, and a new one.
        log.entries
            .borrow_mut()
            .push(raw("late", 1_900, EventClass::DiskError));
        log.entries
            .borrow_mut()
            .push(raw("c", 3_200, EventClass::OutOfMemory));
        let third = reader.read(&second.cursor, at(3_300));
        let kinds: Vec<EventKind> = third.events.iter().map(|event| event.kind).collect();
        assert_eq!(kinds, vec![EventKind::DiskError, EventKind::OutOfMemory]);
        let fourth = reader.read(&third.cursor, at(3_400));
        assert!(fourth.events.is_empty());
    }

    // Mistake caught: a log that returns only its oldest entries (because of the limit) making
    // the cursor skip the rest, so that events are lost for good.
    #[test]
    fn a_truncated_reading_does_not_skip_what_it_did_not_return() {
        let entries: Vec<RawEvent> = (0..5)
            .map(|index| raw(&format!("e{index}"), 100 + index * 10, EventClass::AppHang))
            .collect();
        let log = Log::new(entries);
        let reader = reader(&log, 2);
        let mut cursor = Cursor::new();
        let mut keys = Vec::new();
        for round in 0..6 {
            let read = reader.read(&cursor, at(1_000 + round));
            keys.extend(read.events.iter().map(|event| event.key.clone()));
            cursor = read.cursor;
        }
        assert_eq!(keys.len(), 5, "every entry once: {keys:?}");
        let unique: HashSet<&String> = keys.iter().collect();
        assert_eq!(unique.len(), 5);
    }

    // Mistake caught: a quiet log with a recent entry moving the cursor past the entries that a busy
    // log still has to return, so that they are lost for good.
    #[test]
    fn a_quiet_log_does_not_make_a_busy_one_skip_entries() {
        let mut entries: Vec<RawEvent> = (0..5)
            .map(|index| {
                raw(
                    &format!("e{index}"),
                    100 + index * 10,
                    EventClass::DiskError,
                )
            })
            .collect();
        let mut recent = raw("recent", 900, EventClass::AppCrash);
        recent.source = "Application/Example-Provider 1".to_owned();
        entries.push(recent);
        let log = Log::new(entries);
        let reader = reader(&log, 2);
        let mut cursor = Cursor::new();
        let mut keys = Vec::new();
        for round in 0..6 {
            let read = reader.read(&cursor, at(1_000 + round));
            keys.extend(read.events.iter().map(|event| event.key.clone()));
            cursor = read.cursor;
        }
        assert_eq!(keys.len(), 6, "every entry once: {keys:?}");
    }

    // Mistake caught: more entries than the limit at one moment, which a failing disk writes, keeping
    // the reader at that moment for ever.
    #[test]
    fn a_burst_at_one_moment_does_not_stop_the_reading() {
        let mut entries: Vec<RawEvent> = (0..5)
            .map(|index| raw(&format!("e{index}"), 100, EventClass::DiskError))
            .collect();
        entries.push(raw("later", 200, EventClass::AppCrash));
        let log = Log::new(entries);
        let reader = reader(&log, 2);
        let mut cursor = Cursor::new();
        let mut kinds = Vec::new();
        for round in 0..6 {
            let read = reader.read(&cursor, at(1_000 + round));
            kinds.extend(read.events.iter().map(|event| event.kind));
            cursor = read.cursor;
        }
        assert!(kinds.contains(&EventKind::AppCrash));
    }

    // Mistake caught: a cursor that does not survive being stored (events duplicated after a
    // restart) or a damaged one that stops the service instead of reading from the start.
    #[test]
    fn the_cursor_round_trips_through_json_and_rejects_garbage() {
        let log = Log::new(vec![raw("a", 1_000, EventClass::AppCrash)]);
        let read = reader(&log, 100).read(&Cursor::new(), at(2_000));
        let text = read.cursor.to_json().expect("serialises");
        let back = Cursor::from_json(&text).expect("reads back");
        assert_eq!(back, read.cursor);
        assert!(reader(&log, 100).read(&back, at(2_100)).events.is_empty());
        assert!(matches!(
            Cursor::from_json("{not json"),
            Err(CursorError::Damaged(_))
        ));
        assert_eq!(
            Cursor::from_json("{}").expect("an empty cursor"),
            Cursor::new()
        );
    }

    // Mistake caught: the text of a log entry leaking the person's name, folders, addresses or
    // the paths of an application into a stored event.
    #[test]
    fn events_leave_without_names_paths_or_addresses() {
        let redactor = Redactor::new(&hostspire_platform::Identity {
            user_names: vec!["alice".to_owned()],
            home_dirs: vec![PathBuf::from(r"C:\Users\alice")],
            host_names: vec!["ALICE-PC".to_owned()],
        });
        let mut entry = raw("x", 1_000, EventClass::AppCrash);
        entry.source = r"Application/ALICE-PC Error".to_owned();
        entry.detail = r"Faulting module C:\Users\alice\Games\game.exe, user ALICE-PC\alice, from 10.1.2.3:51234, serial number: ABC123456".to_owned();
        entry.executable = Some(r"C:\Users\alice\Games\game.exe".to_owned());
        let log = Log::new(vec![entry]);
        let reader = StabilityReader::with_source(&log, redactor, StabilityConfig::default());
        let read = reader.read(&Cursor::new(), at(2_000));
        let event = &read.events[0];
        let everything = format!(
            "{} {} {:?} {}",
            event.source, event.summary, event.executable, event.key
        );
        for canary in [
            "alice",
            "ALICE-PC",
            "Users",
            "10.1.2.3",
            "51234",
            "ABC123456",
            "Games",
        ] {
            assert!(!everything.contains(canary), "{canary} in {everything}");
        }
        assert_eq!(event.executable.as_deref(), Some("game.exe"));
        assert!(event.summary.contains("game.exe"));
    }

    // Mistake caught: a log that cannot be read stopping the others, or hidden from the person.
    #[test]
    fn an_unreadable_log_is_reported_and_the_others_still_deliver() {
        let mut log = Log::new(vec![raw("a", 1_000, EventClass::SystemCrash)]);
        log.diagnostics = vec![Diagnostic {
            source: "journal",
            reason: "not allowed to read it".to_owned(),
        }];
        let read = reader(&log, 100).read(&Cursor::new(), at(2_000));
        assert_eq!(read.events.len(), 1);
        assert_eq!(read.report.problems().count(), 1);
        assert!(read.report.get("events.journal").is_some());
    }

    // Mistake caught: a service that was killed reported as a machine that lost power (or the
    // reverse), which would blame the hardware for a software problem.
    #[test]
    fn a_machine_that_went_down_is_told_from_a_service_that_was_killed() {
        let boot = at(1_000);
        let last = Heartbeat::running(at(5_000), Some(boot));
        assert_eq!(startup(None, Some(boot)), Startup::First);
        assert_eq!(
            startup(Some(&Heartbeat::stopped(at(5_000), Some(boot))), Some(boot)),
            Startup::CleanStop
        );
        // The same boot, a few seconds apart in the system's own reckoning.
        assert_eq!(
            startup(Some(&last), Some(at(1_003))),
            Startup::ServiceKilled
        );
        assert_eq!(startup(Some(&last), None), Startup::Unknown);
        let Startup::MachineDown(event) = startup(Some(&last), Some(at(9_000))) else {
            panic!("a different boot means the machine went down");
        };
        assert_eq!(event.kind, EventKind::UncleanShutdown);
        assert_eq!(event.at, at(5_000));
        assert_eq!(event.severity, Severity::Critical);
        // The same facts give the same key, so storing it twice stores it once.
        let Startup::MachineDown(again) = startup(Some(&last), Some(at(9_100))) else {
            panic!("still a different boot");
        };
        assert_eq!(event.key, again.key);
    }

    // Mistake caught: one unclean shutdown stored twice, once from the heartbeat and once from
    // the system log, or an unrelated shutdown a day later swallowed.
    #[test]
    fn the_heartbeat_and_the_log_describe_one_shutdown_once() {
        let Startup::MachineDown(derived) = startup(
            Some(&Heartbeat::running(at(5_000), Some(at(0)))),
            Some(at(9_000)),
        ) else {
            panic!("a different boot");
        };
        let mut logged = derived.clone();
        logged.key = "unclean-shutdown-0123".to_owned();
        logged.source = "System/Kernel-Power 41".to_owned();
        logged.at = at(9_050);
        let mut events = vec![derived.clone(), logged.clone()];
        drop_duplicate_shutdowns(&mut events);
        assert_eq!(events, vec![logged.clone()]);

        let mut much_later = logged;
        much_later.at = at(5_000 + 3 * 86_400);
        let mut events = vec![derived.clone(), much_later.clone()];
        drop_duplicate_shutdowns(&mut events);
        assert_eq!(events, vec![derived, much_later]);
    }

    // Mistake caught: a marker that cannot be told from another one left at the same second, or
    // one that loses the person's text.
    #[test]
    fn a_marker_keeps_its_text_and_has_its_own_key() {
        let redactor = Redactor::default();
        let a = marker("Curve Optimizer -5", at(100), &redactor);
        let b = marker("Curve Optimizer -10", at(100), &redactor);
        assert_eq!(a.summary, "Curve Optimizer -5");
        assert_eq!(a.kind, EventKind::Marker);
        assert_ne!(a.key, b.key);
        assert_eq!(
            a.key,
            marker("  Curve Optimizer -5 ", at(100), &redactor).key
        );
    }
}
