//! What synchronisation writes and reads: the layout of the data repository, the plain JSON files, and
//! how the store hands documents over.
//!
//! `main` holds the marker and a README, written once by setup. Each machine has one branch,
//! `machines/<machine-id>`, with these files at its root:
//!
//! ```text
//! machine.json                        display name, OS, hardware summary
//! inventory/YYYYMMDDTHHMMSSZ.json     one file per change
//! hours/YYYY/MM/DD/HH.json            one closed UTC hour; late data in HH.<n>.json
//! ```
//!
//! Every file says which machine it is about, and a file that names another machine is refused. A
//! path that is already on the branch is never overwritten: content that differs from what is
//! there is published at the next free revision (the next free second, for an inventory), and the
//! store keeps its own identity for the document.
//!
//! A reader skips, and counts, the entries of a file that hold a name it does not know: a metric,
//! an event kind or severity, an activity kind or a session outcome that a newer version added. See
//! [`SYNC_FORMAT`] for the changes that must raise the format instead.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{Date, Month, PrimitiveDateTime, Time, UtcOffset};

use crate::model::lenient::{
    retain_known_events, retain_known_metrics, retain_known_sessions, typed,
};

use super::{
    Event, HourDocument, Inventory, MachineDocument, Metric, MinuteRollup, OffsetDateTime,
    SYNC_FORMAT, SeriesStats, Session, Stats, SyncError, Uuid,
};

/// The file on `main` that marks a repository as a hostspire data repository.
pub(super) const MARKER: &str = ".hostspire-data";

/// The file on `main` that says what the repository is.
pub(super) const README: &str = "README.md";

/// The summary of a machine, at the root of its branch.
pub(super) const MACHINE_FILE: &str = "machine.json";

/// Largest file that is read, unless the configuration says otherwise, so a hostile file cannot fill
/// the memory.
pub(super) const DEFAULT_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// What `README.md` on `main` says.
pub(super) const README_TEXT: &str = "# hostspire data\n\nThis repository holds telemetry that hostspire collected on one or more computers.\nEach machine has its own branch, `machines/<machine-id>`, with plain JSON files:\n`machine.json`, `inventory/` and `hours/YYYY/MM/DD/HH.json`. `main` only holds this file and the\n`.hostspire-data` marker. Nothing here is needed to run hostspire; delete the repository to forget the data.\n";

/// The branch of a machine, without `refs/heads/`.
pub(super) fn branch_name(machine: Uuid) -> String {
    format!("machines/{machine}")
}

/// The highest revision of an hour that a path can name: [`classify`] reads at most six digits.
pub(super) const MOST_REVISION: u32 = 999_999;

/// `hours/YYYY/MM/DD/HH.json`, or `HH.<n>.json` for the late data of revision `n`.
pub(super) fn hour_path(hour: OffsetDateTime, revision: u32) -> String {
    let hour = hour.to_offset(UtcOffset::UTC);
    let revision = if revision == 0 {
        String::new()
    } else {
        format!(".{revision}")
    };
    format!(
        "hours/{:04}/{:02}/{:02}/{:02}{revision}.json",
        hour.year(),
        u8::from(hour.month()),
        hour.day(),
        hour.hour()
    )
}

/// `inventory/YYYYMMDDTHHMMSSZ.json`.
pub(super) fn inventory_path(at: OffsetDateTime) -> String {
    let at = at.to_offset(UtcOffset::UTC);
    format!(
        "inventory/{:04}{:02}{:02}T{:02}{:02}{:02}Z.json",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    )
}

/// What a path on a machine's branch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Machine,
    Inventory(OffsetDateTime),
    Hour { hour: OffsetDateTime, revision: u32 },
}

impl Kind {
    /// The order documents are read in: the summary, then inventories oldest first, then hours oldest
    /// first with late data after the first file of its hour.
    pub(super) fn key(self) -> (u8, i64, u32) {
        match self {
            Kind::Machine => (0, 0, 0),
            Kind::Inventory(at) => (1, at.unix_timestamp(), 0),
            Kind::Hour { hour, revision } => (2, hour.unix_timestamp(), revision),
        }
    }
}

fn digits(text: &str, width: usize) -> Option<u32> {
    if text.len() == width && text.bytes().all(|byte| byte.is_ascii_digit()) {
        text.parse().ok()
    } else {
        None
    }
}

fn inventory_time(name: &str) -> Option<OffsetDateTime> {
    let stem = name.strip_suffix(".json")?;
    if stem.len() != 16
        || !stem.is_ascii()
        || stem.as_bytes()[8] != b'T'
        || stem.as_bytes()[15] != b'Z'
    {
        return None;
    }
    let part = |from: usize, to: usize| digits(stem.get(from..to)?, to - from);
    let date = Date::from_calendar_date(
        i32::try_from(part(0, 4)?).ok()?,
        Month::try_from(u8::try_from(part(4, 6)?).ok()?).ok()?,
        u8::try_from(part(6, 8)?).ok()?,
    )
    .ok()?;
    let time = Time::from_hms(
        u8::try_from(part(9, 11)?).ok()?,
        u8::try_from(part(11, 13)?).ok()?,
        u8::try_from(part(13, 15)?).ok()?,
    )
    .ok()?;
    Some(PrimitiveDateTime::new(date, time).assume_utc())
}

/// What a path of a branch is, or `None` for every path hostspire never writes: other names, links
/// (decided by the caller from the mode), `..`, hidden files and deeper trees.
pub(super) fn classify(path: &str) -> Option<Kind> {
    if path == MACHINE_FILE {
        return Some(Kind::Machine);
    }
    if let Some(name) = path.strip_prefix("inventory/") {
        return inventory_time(name).map(Kind::Inventory);
    }
    let parts: Vec<&str> = path.split('/').collect();
    let [directory, year, month, day, file] = parts.as_slice() else {
        return None;
    };
    if *directory != "hours" {
        return None;
    }
    let date = Date::from_calendar_date(
        i32::try_from(digits(year, 4)?).ok()?,
        Month::try_from(u8::try_from(digits(month, 2)?).ok()?).ok()?,
        u8::try_from(digits(day, 2)?).ok()?,
    )
    .ok()?;
    let stem = file.strip_suffix(".json")?;
    let (hour, revision) = match stem.split_once('.') {
        None => (stem, 0),
        Some((hour, number)) => {
            if number.is_empty() || number.len() > 6 || number.starts_with('0') {
                return None;
            }
            (hour, digits(number, number.len())?)
        }
    };
    let hour = Time::from_hms(u8::try_from(digits(hour, 2)?).ok()?, 0, 0).ok()?;
    Some(Kind::Hour {
        hour: PrimitiveDateTime::new(date, hour).assume_utc(),
        revision,
    })
}

#[derive(Serialize, Deserialize)]
struct Marker {
    format: u32,
}

/// The content of the marker file.
pub(super) fn marker_bytes() -> Vec<u8> {
    format!("{{\"format\":{SYNC_FORMAT}}}\n").into_bytes()
}

/// The format a marker file names, or `None` when it is not a marker.
pub(super) fn marker_format(bytes: &[u8]) -> Option<u32> {
    serde_json::from_slice::<Marker>(bytes)
        .ok()
        .map(|marker| marker.format)
}

fn invalid(error: impl std::fmt::Display) -> SyncError {
    SyncError::Document(error.to_string())
}

fn refuse(reason: &str) -> SyncError {
    SyncError::Document(reason.to_owned())
}

fn check_format(found: u32) -> Result<(), SyncError> {
    if found > SYNC_FORMAT {
        Err(SyncError::NewerFormat {
            found,
            supported: SYNC_FORMAT,
        })
    } else if found == 0 {
        Err(refuse("not a known format"))
    } else {
        Ok(())
    }
}

/// The text of `machine.json`.
pub(super) fn machine_bytes(machine: &MachineDocument) -> Result<Vec<u8>, SyncError> {
    serde_json::to_vec_pretty(machine).map_err(invalid)
}

/// An inventory file as it is written: the machine it is about, and the inventory.
#[derive(Serialize)]
struct InventoryOut<'a> {
    format: u32,
    machine: Uuid,
    inventory: &'a Inventory,
}

/// An inventory file as it is read. The inventory is checked before it is typed, because every
/// field of an inventory has a default and so any object would read as one.
#[derive(Deserialize)]
struct InventoryIn {
    machine: Uuid,
    inventory: Value,
}

/// The text of an inventory file of `machine`.
pub(super) fn inventory_bytes(machine: Uuid, file: &InventoryFile) -> Result<Vec<u8>, SyncError> {
    serde_json::to_vec_pretty(&InventoryOut {
        format: SYNC_FORMAT,
        machine,
        inventory: &file.inventory,
    })
    .map_err(invalid)
}

/// Reads the text of an inventory file: the machine it names and the inventory.
///
/// # Errors
///
/// [`SyncError::NewerFormat`] when it names a newer format and [`SyncError::Document`] when it is not
/// an inventory file, or its inventory is not an object with at least one field of an inventory.
fn decode_inventory(bytes: &[u8]) -> Result<(Uuid, Inventory), SyncError> {
    let head: Head = serde_json::from_slice(bytes).map_err(invalid)?;
    check_format(head.format)?;
    let file: InventoryIn = serde_json::from_slice(bytes).map_err(invalid)?;
    let Value::Object(fields) = &file.inventory else {
        return Err(refuse("the inventory is not an object"));
    };
    let names = serde_json::to_value(Inventory::default()).map_err(invalid)?;
    let expected = names
        .as_object()
        .is_some_and(|names| fields.keys().any(|key| names.contains_key(key)));
    if !expected {
        return Err(refuse("the inventory has none of the expected fields"));
    }
    let inventory = serde_json::from_value(file.inventory).map_err(invalid)?;
    Ok((file.machine, inventory))
}

/// Reads the text of `machine.json`.
///
/// # Errors
///
/// [`SyncError::NewerFormat`] when it names a newer format and [`SyncError::Document`] when it is not
/// a machine summary.
pub(super) fn decode_machine(bytes: &[u8]) -> Result<MachineDocument, SyncError> {
    let head: Head = serde_json::from_slice(bytes).map_err(invalid)?;
    check_format(head.format)?;
    serde_json::from_slice(bytes).map_err(invalid)
}

fn json<T: Serialize>(value: &T) -> Result<String, SyncError> {
    serde_json::to_string(value).map_err(invalid)
}

/// A time as the file writes it, ISO 8601 in UTC.
#[derive(Serialize)]
struct Instant(#[serde(with = "time::serde::rfc3339")] OffsetDateTime);

/// One series of the file: the statistics of every minute from `start`, as parallel columns. A minute
/// without readings is `null` in every column.
#[derive(Serialize, Deserialize)]
struct Columns {
    metric: Metric,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    start: OffsetDateTime,
    count: Vec<Option<u64>>,
    sum: Vec<Option<f64>>,
    min: Vec<Option<f64>>,
    max: Vec<Option<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    p95: Option<Vec<Option<f64>>>,
}

#[derive(Deserialize)]
struct Head {
    format: u32,
}

#[derive(Deserialize)]
struct Body {
    format: u32,
    machine: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    hour: OffsetDateTime,
    series: Vec<Columns>,
    sessions: Vec<Session>,
    #[serde(default)]
    session_details: Vec<Value>,
    events: Vec<Event>,
}

/// The body of an hour file before the names in it are checked: its series, sessions and events are
/// still JSON, so the ones this version cannot name can be left out before they are typed.
#[derive(Deserialize)]
struct LooseBody {
    format: u32,
    machine: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    hour: OffsetDateTime,
    series: Vec<Value>,
    sessions: Vec<Value>,
    #[serde(default)]
    session_details: Vec<Value>,
    events: Vec<Value>,
}

/// Reads a body that holds names this version does not know, leaving out what holds them and
/// counting it.
fn known_part(bytes: &[u8]) -> Result<(Body, usize), SyncError> {
    let mut loose: LooseBody = serde_json::from_slice(bytes).map_err(invalid)?;
    let mut unknown = retain_known_metrics(&mut loose.series);
    unknown += retain_known_sessions(&mut loose.sessions, &mut loose.session_details);
    unknown += retain_known_events(&mut loose.events);
    let body = Body {
        format: loose.format,
        machine: loose.machine,
        hour: loose.hour,
        series: typed(loose.series).map_err(invalid)?,
        sessions: typed(loose.sessions).map_err(invalid)?,
        session_details: loose.session_details,
        events: typed(loose.events).map_err(invalid)?,
    };
    Ok((body, unknown))
}

fn finite(value: f64) -> Result<f64, SyncError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(refuse("a value is not a finite number"))
    }
}

fn to_columns(minutes: &[MinuteRollup]) -> Result<Vec<Columns>, SyncError> {
    type Group<'a> = (Metric, BTreeMap<i64, &'a SeriesStats>);
    let mut groups: BTreeMap<(String, Option<String>), Group<'_>> = BTreeMap::new();
    for minute in minutes {
        let at = minute.minute.unix_timestamp();
        if at.rem_euclid(60) != 0 || minute.minute.nanosecond() != 0 {
            return Err(refuse("a minute does not start on a minute boundary"));
        }
        for stats in &minute.series {
            let key = (stats.metric.name().to_owned(), stats.label.clone());
            let group = groups
                .entry(key)
                .or_insert_with(|| (stats.metric, BTreeMap::new()));
            if group.1.insert(at, stats).is_some() {
                return Err(refuse("a series appears twice in one minute"));
            }
        }
    }
    let mut columns = Vec::with_capacity(groups.len());
    for ((_, label), (metric, by_minute)) in groups {
        let (Some((first, _)), Some((last, _))) =
            (by_minute.first_key_value(), by_minute.last_key_value())
        else {
            continue;
        };
        let (first, last) = (*first, *last);
        let length = usize::try_from((last - first) / 60 + 1).map_err(invalid)?;
        let mut column = Columns {
            metric,
            label,
            start: OffsetDateTime::from_unix_timestamp(first).map_err(invalid)?,
            count: vec![None; length],
            sum: vec![None; length],
            min: vec![None; length],
            max: vec![None; length],
            p95: None,
        };
        let mut p95: Vec<Option<f64>> = vec![None; length];
        let mut any = false;
        for (at, stats) in by_minute {
            let index = usize::try_from((at - first) / 60).map_err(invalid)?;
            column.count[index] = Some(stats.stats.count);
            column.sum[index] = Some(finite(stats.stats.sum)?);
            column.min[index] = Some(finite(stats.stats.min)?);
            column.max[index] = Some(finite(stats.stats.max)?);
            if let Some(value) = stats.p95 {
                p95[index] = Some(finite(value)?);
                any = true;
            }
        }
        if any {
            column.p95 = Some(p95);
        }
        columns.push(column);
    }
    Ok(columns)
}

fn from_columns(mut columns: Vec<Columns>) -> Result<Vec<MinuteRollup>, SyncError> {
    columns.sort_by(|a, b| (a.metric.name(), &a.label).cmp(&(b.metric.name(), &b.label)));
    let mut by_minute: BTreeMap<i64, Vec<SeriesStats>> = BTreeMap::new();
    for column in columns {
        let length = column.count.len();
        let p95_differs = column
            .p95
            .as_ref()
            .is_some_and(|values| values.len() != length);
        if column.sum.len() != length
            || column.min.len() != length
            || column.max.len() != length
            || p95_differs
        {
            return Err(refuse("the columns of a series differ in length"));
        }
        let start = column.start.unix_timestamp();
        for (index, count) in column.count.iter().enumerate() {
            let Some(count) = *count else {
                continue;
            };
            let (Some(sum), Some(min), Some(max)) =
                (column.sum[index], column.min[index], column.max[index])
            else {
                return Err(refuse("a column has a gap where another has a value"));
            };
            let p95 = column.p95.as_ref().and_then(|values| values[index]);
            let at = start + 60 * i64::try_from(index).map_err(invalid)?;
            by_minute.entry(at).or_default().push(SeriesStats {
                metric: column.metric,
                label: column.label.clone(),
                stats: Stats {
                    count,
                    sum,
                    min,
                    max,
                },
                p05: None,
                p95,
                foreground: None,
            });
        }
    }
    by_minute
        .into_iter()
        .map(|(at, series)| {
            Ok(MinuteRollup {
                minute: OffsetDateTime::from_unix_timestamp(at).map_err(invalid)?,
                series,
            })
        })
        .collect()
}

/// Appends `"name": [` with one item per line and `]`.
fn block<T: Serialize>(
    out: &mut String,
    name: &str,
    items: &[T],
    last: bool,
) -> Result<(), SyncError> {
    out.push_str(&format!("\"{name}\": ["));
    for (index, item) in items.iter().enumerate() {
        out.push_str(if index == 0 { "\n" } else { ",\n" });
        out.push_str(&json(item)?);
    }
    out.push_str(if items.is_empty() { "]" } else { "\n]" });
    out.push_str(if last { "\n" } else { ",\n" });
    Ok(())
}

/// One closed UTC hour, or the late data of one, as the file `hours/YYYY/MM/DD/HH.json`.
///
/// The file is plain JSON that a person can read on the Git host. Metrics are named, values are in
/// their real units, times are ISO 8601, the field order is fixed, and every series, session and event
/// is one line. The minutes are grouped by series, with the start of the series and one parallel column
/// each for the count, sum, minimum and maximum of every minute, so a name is not repeated 60 times.
/// Numbers are written with the fewest digits that read back as the same number, so the short decimals
/// of values kept at the resolution of their metric come back exactly. Reading gives the minutes oldest
/// first and, within a minute, the series sorted by metric name and label, which is the order the store
/// writes them in.
#[derive(Debug, Clone, PartialEq)]
pub struct HourFile {
    /// 0 for the first file of the hour, then 1, 2 and so on for late data.
    pub revision: u32,
    /// The minute rollups, sessions and events of the hour.
    pub document: HourDocument,
    /// What the model's sessions lack (program, foreground time, versions and 10 second series), one
    /// entry per session of `document` in the same order, as the store defines it.
    pub session_details: Vec<Value>,
}

impl HourFile {
    /// The text of the file.
    ///
    /// # Errors
    ///
    /// [`SyncError::Document`] when a value is not a finite number, a minute does not start on a
    /// minute boundary, or a series appears twice in one minute.
    pub fn encode(&self) -> Result<Vec<u8>, SyncError> {
        let document = &self.document;
        let mut out = String::from("{\n");
        out.push_str(&format!("\"format\": {},\n", document.format));
        out.push_str(&format!("\"machine\": {},\n", json(&document.machine)?));
        out.push_str(&format!(
            "\"hour\": {},\n",
            json(&Instant(document.hour.to_offset(UtcOffset::UTC)))?
        ));
        block(&mut out, "series", &to_columns(&document.minutes)?, false)?;
        block(&mut out, "sessions", &document.sessions, false)?;
        block(&mut out, "session_details", &self.session_details, false)?;
        block(&mut out, "events", &document.events, true)?;
        out.push_str("}\n");
        Ok(out.into_bytes())
    }

    /// Reads the text of an hour file. `revision` comes from the file name.
    ///
    /// A series, session or event that holds a name this version does not know (a metric, an event
    /// kind or severity, an activity kind or a session outcome added by a newer version) is left
    /// out, and the rest is read.
    ///
    /// # Errors
    ///
    /// [`SyncError::NewerFormat`] when the file names a newer format than this version reads, and
    /// [`SyncError::Document`] when it is larger than 64 MiB or is not an hour file.
    pub fn decode(revision: u32, bytes: &[u8]) -> Result<HourFile, SyncError> {
        HourFile::decode_counting(revision, bytes).map(|(file, _)| file)
    }

    /// Like [`HourFile::decode`], and also says how many entries of the file were left out because
    /// they hold a name this version does not know.
    pub(super) fn decode_counting(
        revision: u32,
        bytes: &[u8],
    ) -> Result<(HourFile, usize), SyncError> {
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > DEFAULT_MAX_FILE_BYTES {
            return Err(refuse("the file is too large"));
        }
        let head: Head = serde_json::from_slice(bytes).map_err(invalid)?;
        check_format(head.format)?;
        // Most files are known to this version whole, and are read in one pass. Only a file that
        // fails is read again as JSON to find out whether it holds a name added by a newer version.
        let (body, unknown) = match serde_json::from_slice::<Body>(bytes) {
            Ok(body) => (body, 0),
            Err(_) => known_part(bytes)?,
        };
        let file = HourFile {
            revision,
            document: HourDocument {
                format: body.format,
                machine: body.machine,
                hour: body.hour,
                minutes: from_columns(body.series)?,
                sessions: body.sessions,
                events: body.events,
            },
            session_details: body.session_details,
        };
        Ok((file, unknown))
    }
}

/// An inventory that changed, as the file `inventory/<timestamp>.json`.
///
/// The file holds the format, the machine it is about and the JSON of the [`Inventory`], so a file
/// that was copied to the wrong branch, or is not an inventory at all, is refused when read. The
/// time is in its name, to the second; when two different inventories of one machine fall in the same
/// second, the later one is published under the next free second.
#[derive(Debug, Clone, PartialEq)]
pub struct InventoryFile {
    /// When the inventory was recorded.
    pub at: OffsetDateTime,
    /// What the machine was.
    pub inventory: Inventory,
}

/// What the store has to publish.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    /// The summary of the machine, written as `machine.json`.
    pub machine: MachineDocument,
    /// Closed hours, oldest first.
    pub hours: Vec<HourFile>,
    /// Inventories that changed, oldest first.
    pub inventories: Vec<InventoryFile>,
}

impl Pending {
    /// Whether there is nothing to confirm after publishing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hours.is_empty() && self.inventories.is_empty()
    }

    /// What the store is told after the push succeeded.
    #[must_use]
    pub fn published(&self) -> Published {
        Published {
            hours: self
                .hours
                .iter()
                .map(|file| (file.document.hour, file.revision))
                .collect(),
            inventories: self.inventories.iter().map(|file| file.at).collect(),
        }
    }

    /// The files these documents become, as a path and the exact text that would be published.
    ///
    /// # Errors
    ///
    /// [`SyncError::Document`] when a document cannot be written.
    pub fn render(&self) -> Result<Vec<(String, Vec<u8>)>, SyncError> {
        let mut files = vec![(MACHINE_FILE.to_owned(), machine_bytes(&self.machine)?)];
        for hour in &self.hours {
            files.push((hour_path(hour.document.hour, hour.revision), hour.encode()?));
        }
        for inventory in &self.inventories {
            files.push((
                inventory_path(inventory.at),
                inventory_bytes(self.machine.machine, inventory)?,
            ));
        }
        Ok(files)
    }
}

/// What reached the remote, for the store to mark as synchronised.
///
/// Each entry is the identity the store gave the document, not the path it was published at: when
/// the path of a document was taken by different content, the document went to the next free
/// revision or second, and is confirmed under its own hour and revision, or its own time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    /// The hour and revision of each published hour file.
    pub hours: Vec<(OffsetDateTime, u32)>,
    /// The time of each published inventory.
    pub inventories: Vec<OffsetDateTime>,
}

/// A file of another machine that was read from the repository.
#[derive(Debug, Clone, PartialEq)]
pub enum Document {
    /// The summary of the machine.
    Machine(MachineDocument),
    /// One hour, or the late data of one.
    Hour(HourFile),
    /// An inventory that changed.
    Inventory(Box<InventoryFile>),
}

impl Document {
    /// Reads one file of the branch of `machine`, which `kind` says what it is, and says how many of
    /// its entries were left out because they hold a name a newer version added.
    ///
    /// The reason is why the file is left out: not a valid file of its kind, written in a newer
    /// format, or not about this machine and hour.
    pub(super) fn decode(
        machine: Uuid,
        kind: Kind,
        bytes: &[u8],
    ) -> Result<(Document, usize), &'static str> {
        const MALFORMED: &str = "not a valid file of its kind";
        const NEWER: &str = "written in a newer format than this version reads";
        const FOREIGN: &str = "does not belong to this machine or hour";
        match kind {
            Kind::Machine => match decode_machine(bytes) {
                Ok(document) if document.machine == machine => Ok((Document::Machine(document), 0)),
                Ok(_) => Err(FOREIGN),
                Err(SyncError::NewerFormat { .. }) => Err(NEWER),
                Err(_) => Err(MALFORMED),
            },
            Kind::Hour { hour, revision } => match HourFile::decode_counting(revision, bytes) {
                Ok((file, unknown))
                    if file.document.machine == machine && file.document.hour == hour =>
                {
                    Ok((Document::Hour(file), unknown))
                }
                Ok(_) => Err(FOREIGN),
                Err(SyncError::NewerFormat { .. }) => Err(NEWER),
                Err(_) => Err(MALFORMED),
            },
            Kind::Inventory(at) => match decode_inventory(bytes) {
                Ok((owner, inventory)) if owner == machine => Ok((
                    Document::Inventory(Box::new(InventoryFile { at, inventory })),
                    0,
                )),
                Ok(_) => Err(FOREIGN),
                Err(SyncError::NewerFormat { .. }) => Err(NEWER),
                Err(_) => Err(MALFORMED),
            },
        }
    }
}

/// A file that was left out when reading a machine, and why. It is reported, never fatal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// The path on the branch of the machine.
    pub path: String,
    /// What is wrong with it.
    pub reason: &'static str,
}

/// The side of the store that synchronisation talks to.
///
/// Synchronisation and the store do not know each other; an adapter implements this trait on top of
/// the store. Documents are handed out again until they are confirmed, so a crash at any point loses
/// nothing and repeats nothing.
pub trait Source {
    /// What goes wrong in the store.
    type Error: std::error::Error + Send + Sync + 'static;

    /// The documents waiting to be published, stamped with this machine id. The store may freeze them
    /// so that the same documents come back until they are confirmed.
    ///
    /// # Errors
    ///
    /// Whatever the store fails with; nothing is handed over then.
    fn pending(&mut self, machine: Uuid, now: OffsetDateTime) -> Result<Pending, Self::Error>;

    /// How many documents the store still holds back after the last call of [`Source::pending`],
    /// because it hands over a limited amount at a time. [`Synchroniser::publish`](super::Synchroniser::publish)
    /// adds it to what it reports as remaining, so that the caller publishes again without delay.
    /// A store that hands over everything at once keeps the default, none.
    fn remaining(&self) -> usize {
        0
    }

    /// The documents [`Source::pending`] would hand over now, without freezing, changing or
    /// confirming anything, for a preview.
    ///
    /// # Errors
    ///
    /// Whatever the store fails with.
    fn preview(&mut self, machine: Uuid, now: OffsetDateTime) -> Result<Pending, Self::Error>;

    /// Confirms what reached the remote, so it is not handed out again. Repeating a confirmation
    /// must be harmless.
    ///
    /// # Errors
    ///
    /// Whatever the store fails with; the documents are handed out again and found already
    /// published.
    fn published(&mut self, published: &Published) -> Result<(), Self::Error>;
}

/// What the next publication would publish, as the path and the exact text of each file, for
/// `sync preview`. Nothing is sent, frozen or confirmed.
///
/// The files are the documents the store hands over in one step, as they would be written. The
/// preview does not look at the remote, so it still shows a file the branch already holds, such as an
/// unchanged `machine.json`, which the publication then leaves alone, and it shows a document at its
/// own path where the publication would move it to the next free revision.
///
/// # Errors
///
/// [`SyncError::Source`] when the store fails, and [`SyncError::Document`] when a document cannot be
/// written.
pub fn preview<S: Source>(
    source: &mut S,
    machine: Uuid,
    now: OffsetDateTime,
) -> Result<Vec<(String, Vec<u8>)>, SyncError> {
    source
        .preview(machine, now)
        .map_err(|error| SyncError::Source(Box::new(error)))?
        .render()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches a path that hostspire never writes being read as data: parents, links' hiding places,
    /// hidden files, a revision written with leading zeros or another depth.
    #[test]
    fn only_the_paths_hostspire_writes_are_data() {
        for path in [
            "machine.json",
            "inventory/20260302T101500Z.json",
            "hours/2026/03/02/10.json",
            "hours/2026/03/02/10.12.json",
        ] {
            assert!(classify(path).is_some(), "{path}");
        }
        for path in [
            "",
            "evil.sh",
            "../machine.json",
            "hours/../machine.json",
            "hours/2026/03/02/../../x.json",
            "hours/2026/03/02/10.json/extra",
            "hours/2026/13/02/10.json",
            "hours/2026/03/02/24.json",
            "hours/2026/03/02/10.01.json",
            "hours/2026/03/02/10.0.json",
            "hours/2026/03/02/.hidden.json",
            "hours/2026/03/02/10.json.zst",
            "inventory/../machine.json",
            "inventory/20260302T101500.json",
            "/machine.json",
        ] {
            assert!(classify(path).is_none(), "{path}");
        }
    }
}
