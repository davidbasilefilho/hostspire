//! Documents for the data repository: closed UTC hours, with late data as numbered revisions.
//!
//! Handing data out is a two-step exchange so a crash can neither lose nor repeat any of it.
//! [`Store::take_exports`] moves the data that is new since the last exchange into frozen hour
//! documents, one hour in each transaction, which also clears it from the pending state, and keeps the
//! documents until [`Store::acknowledge`] confirms they were published. Taking again before that
//! returns the same documents. [`Store::preview_exports`] shows what the next taking would hand out and
//! changes nothing.
//!
//! A call hands out a bounded amount ([`MOST_EXPORT_HOURS`], [`MOST_EXPORT_BYTES`]) and says how much
//! waits ([`Exports::remaining`]), so a backlog of months is published step by step: each step holds
//! little memory, and the database is locked for one hour at a time.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::blocks::{Aggregate, Point, aggregate, decode_aggregates, decode_tick};
use super::instant::{HOUR_MS, floor, from_ms, to_ms};
use super::programs::{SessionExtras, record_from_row};
use super::records::event_from_row;
use super::series::SessionSeries;
use super::{
    Event, HourDocument, Inventory, MachineDocument, Metric, MinuteRollup, OffsetDateTime,
    SYNC_FORMAT, SeriesStats, Store, StoreError,
};
use crate::model::lenient::{
    retain_known_events, retain_known_minutes, retain_known_sessions, typed,
};

/// The most hour documents one call of [`Store::take_exports`] hands out.
pub const MOST_EXPORT_HOURS: usize = 48;

/// About the most bytes of documents, as they are stored, that one call hands out. A document that is
/// larger than this alone is handed out alone, because an hour cannot be split.
pub const MOST_EXPORT_BYTES: usize = 8 * 1024 * 1024;

/// The most changed inventories one call hands out.
pub const MOST_EXPORT_INVENTORIES: usize = 16;

/// What leaves the machine. Everything here is off by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportOptions {
    /// Include the per-executable `process.*` series, whose labels are process names outside sessions.
    pub include_processes: bool,
    /// Include the project name of build sessions.
    pub include_projects: bool,
}

/// One hour of data ready to be published.
#[derive(Debug, Clone, PartialEq)]
pub struct HourExport {
    /// 0 for the first document of the hour, then 1, 2 and so on for late data, which is never merged
    /// into a document that was already published.
    pub revision: u32,
    /// The data. Minute rollups hold only what is new since the previous revision of the hour, so
    /// the revisions of an hour merge into the whole hour.
    pub document: HourDocument,
    /// What the model's sessions of `document` lack: their program, foreground time, versions and
    /// 10 second series. One entry per session, in the same order, written next to the document as
    /// `session_details`.
    pub session_details: Vec<SessionExtras>,
}

/// What is frozen for one hour: the document and the details of its sessions.
#[derive(serde::Serialize, serde::Deserialize)]
struct Frozen {
    document: HourDocument,
    session_details: Vec<SessionExtras>,
}

/// A frozen document before the names in it are checked, for one that a newer version wrote.
#[derive(Deserialize)]
struct LooseFrozen {
    document: LooseDocument,
    session_details: Vec<Value>,
}

/// [`HourDocument`] with the entries that hold names still to be checked as JSON.
#[derive(Deserialize)]
struct LooseDocument {
    format: u32,
    machine: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    hour: OffsetDateTime,
    minutes: Vec<Value>,
    sessions: Vec<Value>,
    events: Vec<Value>,
}

/// An inventory that changed, ready to be published.
#[derive(Debug, Clone, PartialEq)]
pub struct InventoryExport {
    /// When it was recorded.
    pub at: OffsetDateTime,
    /// What the machine was.
    pub inventory: Inventory,
}

/// Everything waiting to be published, as far as one call hands it out.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Exports {
    /// Hour documents, oldest first.
    pub hours: Vec<HourExport>,
    /// Inventories, oldest first.
    pub inventories: Vec<InventoryExport>,
    /// How many hour documents and inventories wait for a later call, because one call hands out a
    /// limited amount ([`MOST_EXPORT_HOURS`], [`MOST_EXPORT_BYTES`] and [`MOST_EXPORT_INVENTORIES`]).
    /// Publish again without delay while it is above zero.
    pub remaining: usize,
    /// How many entries were left out of the documents because they hold a name that a newer version
    /// of hostspire added: a metric, an event kind or severity, an activity kind or a session outcome.
    /// What was left out is not published, so a person should be told.
    pub skipped: usize,
}

fn is_process_metric(name: &str) -> bool {
    name.starts_with("process.")
}

/// The names of the metrics this build knows, as the list of an SQL `IN`. They are constants of the
/// program, so nothing from outside reaches the statement.
fn known_metrics_sql() -> String {
    Metric::ALL
        .iter()
        .map(|metric| format!("'{}'", metric.name()))
        .collect::<Vec<_>>()
        .join(",")
}

/// A series that may leave the machine, as the documents name it.
struct Exported {
    metric: Metric,
    label: Option<String>,
    scale: f64,
}

/// The series that may leave the machine, by id.
fn exported_series(
    conn: &Connection,
    options: ExportOptions,
) -> Result<HashMap<i64, Exported>, StoreError> {
    let mut statement = conn.prepare("SELECT id, metric, label, scale FROM series")?;
    let mut rows = statement.query([])?;
    let mut series = HashMap::new();
    while let Some(row) = rows.next()? {
        let (id, name, label, scale): (i64, String, String, f64) =
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        // A metric this build does not know was written by a newer one.
        let Some(metric) = Metric::from_name(&name) else {
            continue;
        };
        if is_process_metric(&name) && !options.include_processes {
            continue;
        }
        series.insert(
            id,
            Exported {
                metric,
                label: (!label.is_empty()).then_some(label),
                scale,
            },
        );
    }
    Ok(series)
}

/// The minute rollups of the hour that are new since the last export, oldest minute first: the pending
/// rollups, and the readings still in ticks, which become rollups here exactly as packing would make them.
/// Exporting packs first, so then no tick of a closed hour is left and only the preview meets them. A
/// series that has both, as an hour packed before late readings came in does, is merged per minute.
fn pending_minutes(
    conn: &Connection,
    hour: i64,
    exported: &HashMap<i64, Exported>,
) -> Result<Vec<MinuteRollup>, StoreError> {
    let mut merged: BTreeMap<(i64, i64), Aggregate> = BTreeMap::new();
    let mut fold = |id: i64, minute: Aggregate| -> Result<(), StoreError> {
        match merged.entry((id, minute.minute)) {
            Entry::Occupied(mut same) => same.get_mut().merge(&minute)?,
            Entry::Vacant(slot) => {
                slot.insert(minute);
            }
        }
        Ok(())
    };

    let mut statement = conn.prepare("SELECT series, data FROM rollup_pending WHERE hour = ?1")?;
    let mut rows = statement.query([hour])?;
    while let Some(row) = rows.next()? {
        let (id, data): (i64, Vec<u8>) = (row.get(0)?, row.get(1)?);
        if exported.contains_key(&id) {
            for minute in decode_aggregates(hour, &data)? {
                fold(id, minute)?;
            }
        }
    }

    let mut points: BTreeMap<i64, Vec<Point>> = BTreeMap::new();
    let mut statement =
        conn.prepare("SELECT at, data FROM tick WHERE at >= ?1 AND at < ?2 ORDER BY at")?;
    let mut rows = statement.query((hour, hour + HOUR_MS))?;
    while let Some(row) = rows.next()? {
        let (at, data): (i64, Vec<u8>) = (row.get(0)?, row.get(1)?);
        for (id, steps) in decode_tick(&data)? {
            if exported.contains_key(&id) {
                points.entry(id).or_default().push(Point { at, steps });
            }
        }
    }
    for (id, points) in points {
        for minute in aggregate(&points)? {
            fold(id, minute)?;
        }
    }

    let mut by_minute: BTreeMap<i64, Vec<SeriesStats>> = BTreeMap::new();
    for ((id, minute), rollup) in merged {
        let Some(series) = exported.get(&id) else {
            continue;
        };
        by_minute.entry(minute).or_default().push(SeriesStats {
            metric: series.metric,
            label: series.label.clone(),
            stats: rollup.stats(series.scale)?,
            p05: None,
            p95: None,
            foreground: None,
        });
    }
    by_minute
        .into_iter()
        .map(|(minute, mut series)| {
            series.sort_by(|a, b| (a.metric.name(), &a.label).cmp(&(b.metric.name(), &b.label)));
            Ok(MinuteRollup {
                minute: from_ms(minute)?,
                series,
            })
        })
        .collect()
}

/// What an hour holds that is not frozen yet. Entries that hold a name a newer version added are left
/// out and counted in `skipped`.
fn hour_document(
    conn: &Connection,
    machine: Uuid,
    hour: i64,
    exported: &HashMap<i64, Exported>,
    options: ExportOptions,
    skipped: &mut usize,
) -> Result<Frozen, StoreError> {
    let end = hour + HOUR_MS;

    let minutes = pending_minutes(conn, hour, exported)?;

    // A session leaves once, in the hour it ended, however many hours or days it lasted.
    let mut sessions = Vec::new();
    let mut session_details = Vec::new();
    let mut statement = conn.prepare(
        "SELECT session.*, session_series.data AS series FROM session
         LEFT JOIN session_series ON session_series.session = session.id
         WHERE exported = 0 AND ended_at >= ?1 AND ended_at < ?2 ORDER BY ended_at, id",
    )?;
    let mut rows = statement.query((hour, end))?;
    while let Some(row) = rows.next()? {
        let Some(mut record) = record_from_row(row, skipped)? else {
            *skipped += 1;
            continue;
        };
        let series: Option<Vec<u8>> = row.get("series")?;
        record.detail.series = series
            .map(|data| SessionSeries::decode(&data, skipped))
            .transpose()?;
        session_details.push(SessionExtras {
            id: record.session.id,
            detail: record.detail,
        });
        sessions.push(record.session);
    }

    let mut events: Vec<Event> = Vec::new();
    let mut statement = conn.prepare(
        "SELECT * FROM event WHERE exported = 0 AND at >= ?1 AND at < ?2 ORDER BY at, key",
    )?;
    let mut rows = statement.query((hour, end))?;
    while let Some(row) = rows.next()? {
        match event_from_row(row)? {
            Some(event) => events.push(event),
            None => *skipped += 1,
        }
    }

    let mut frozen = Frozen {
        document: HourDocument {
            format: SYNC_FORMAT,
            machine,
            hour: from_ms(hour)?,
            minutes,
            sessions,
            events,
        },
        session_details,
    };
    restrict(&mut frozen, options);
    Ok(frozen)
}

/// Takes out of a document what the options do not let leave the machine: the series of other
/// processes and the name of a project. It is applied to a document when it is frozen and again each
/// time it is handed out, because a document frozen while an option was on must not leave once the
/// option is off.
fn restrict(frozen: &mut Frozen, options: ExportOptions) {
    if !options.include_processes {
        for minute in &mut frozen.document.minutes {
            minute
                .series
                .retain(|stats| !is_process_metric(stats.metric.name()));
        }
        frozen
            .document
            .minutes
            .retain(|minute| !minute.series.is_empty());
    }
    if !options.include_projects {
        for session in &mut frozen.document.sessions {
            session.activity.project = None;
        }
        for extras in &mut frozen.session_details {
            extras.detail.program = without_project(std::mem::take(&mut extras.detail.program));
        }
    }
}

/// The identity of a build, `build:<project>:<tool>`, with the project unknown. Any other identity holds
/// no project and stays.
fn without_project(program: String) -> String {
    match program
        .strip_prefix("build:")
        .and_then(|rest| rest.rsplit_once(':'))
    {
        Some((_, tool)) => format!("build:?:{tool}"),
        None => program,
    }
}

/// Clears everything of the hour that was frozen from the pending state, so it is exported exactly
/// once. Pending rollups of a metric this build does not know stay: a newer version of hostspire
/// exports them, and clearing them would lose them.
fn clear_pending(conn: &Connection, hour: i64) -> Result<(), StoreError> {
    let end = hour + HOUR_MS;
    conn.execute(
        &format!(
            "DELETE FROM rollup_pending WHERE hour = ?1
               AND series IN (SELECT id FROM series WHERE metric IN ({}))",
            known_metrics_sql()
        ),
        [hour],
    )?;
    conn.execute(
        "UPDATE session SET exported = 1 WHERE exported = 0 AND ended_at >= ?1 AND ended_at < ?2",
        (hour, end),
    )?;
    conn.execute(
        "UPDATE event SET exported = 1 WHERE exported = 0 AND at >= ?1 AND at < ?2",
        (hour, end),
    )?;
    Ok(())
}

/// The hours that hold something to freeze, oldest first. Pending rollups of a metric this build does
/// not know do not count, because they are not frozen.
fn candidate_hours(conn: &Connection, closed_before: i64) -> Result<Vec<i64>, StoreError> {
    let mut statement = conn.prepare(&format!(
        "SELECT h FROM (
             SELECT hour AS h FROM rollup_pending WHERE hour < ?1
                 AND series IN (SELECT id FROM series WHERE metric IN ({}))
             UNION SELECT at / ?2 * ?2 FROM tick WHERE at < ?1
             UNION SELECT ended_at / ?2 * ?2 FROM session
                 WHERE exported = 0 AND ended_at IS NOT NULL AND ended_at < ?1
             UNION SELECT at / ?2 * ?2 FROM event WHERE exported = 0 AND at < ?1
         ) ORDER BY h",
        known_metrics_sql()
    ))?;
    let rows = statement.query_map((closed_before, HOUR_MS), |row| row.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The revision the next document of an hour gets.
fn next_revision(conn: &Connection, hour: i64) -> Result<i64, StoreError> {
    let revision: Option<i64> = conn
        .query_row(
            "SELECT next_revision FROM export_hour WHERE hour = ?1",
            [hour],
            |row| row.get(0),
        )
        .optional()?;
    Ok(revision.unwrap_or(0))
}

/// Whether there is nothing to publish in a document, which happens when all that was pending is
/// data that does not leave the machine.
fn is_empty(frozen: &Frozen) -> bool {
    let document = &frozen.document;
    document.minutes.is_empty() && document.sessions.is_empty() && document.events.is_empty()
}

fn export_of(
    revision: i64,
    document: HourDocument,
    session_details: Vec<SessionExtras>,
) -> Result<HourExport, StoreError> {
    Ok(HourExport {
        revision: u32::try_from(revision)
            .map_err(|_| StoreError::Corrupt("revision".to_owned()))?,
        document,
        session_details,
    })
}

/// A document waiting to be handed out, with the size it has as stored.
struct Held {
    hour: i64,
    revision: i64,
    bytes: usize,
    frozen: Frozen,
}

impl Held {
    fn into_export(self) -> Result<HourExport, StoreError> {
        export_of(
            self.revision,
            self.frozen.document,
            self.frozen.session_details,
        )
    }
}

/// How much one call hands out: at most [`MOST_EXPORT_HOURS`] documents of about
/// [`MOST_EXPORT_BYTES`] altogether, and at least one, however large it is.
#[derive(Default)]
struct Cut {
    count: usize,
    bytes: usize,
}

impl Cut {
    /// Whether a document of `bytes` still fits, which counts it in when it does.
    fn admits(&mut self, bytes: usize) -> bool {
        let fits = self.count == 0
            || (self.count < MOST_EXPORT_HOURS
                && self.bytes.saturating_add(bytes) <= MOST_EXPORT_BYTES);
        if fits {
            self.count += 1;
            self.bytes = self.bytes.saturating_add(bytes);
        }
        fits
    }
}

/// Reads a frozen document. One that a newer version wrote may hold names this version does not know;
/// the entries that hold them are left out and counted in `skipped`, and the rest is read.
fn read_frozen(text: &str, skipped: &mut usize) -> Result<Frozen, StoreError> {
    if let Ok(frozen) = serde_json::from_str::<Frozen>(text) {
        return Ok(frozen);
    }
    let mut loose: LooseFrozen = serde_json::from_str(text)?;
    *skipped += retain_known_minutes(&mut loose.document.minutes);
    *skipped += retain_known_sessions(&mut loose.document.sessions, &mut loose.session_details);
    *skipped += retain_known_events(&mut loose.document.events);
    let document = loose.document;
    Ok(Frozen {
        document: HourDocument {
            format: document.format,
            machine: document.machine,
            hour: document.hour,
            minutes: typed(document.minutes)?,
            sessions: typed(document.sessions)?,
            events: typed(document.events)?,
        },
        session_details: typed(loose.session_details)?,
    })
}

/// How many documents are frozen and not confirmed.
fn frozen_count(conn: &Connection) -> Result<usize, StoreError> {
    let count: i64 = conn.query_row("SELECT count(*) FROM export_batch", [], |row| row.get(0))?;
    usize::try_from(count).map_err(|_| StoreError::Corrupt("a negative count".to_owned()))
}

/// The documents frozen and not yet confirmed, oldest first, as many as one call hands out, stamped
/// with `machine` and with the options applied. Only what is handed out is read from the database.
fn frozen_documents(
    conn: &Connection,
    machine: Uuid,
    options: ExportOptions,
    skipped: &mut usize,
) -> Result<Vec<Held>, StoreError> {
    let mut statement =
        conn.prepare("SELECT hour, revision, document FROM export_batch ORDER BY hour, revision")?;
    let mut rows = statement.query([])?;
    let mut cut = Cut::default();
    let mut held = Vec::new();
    while let Some(row) = rows.next()? {
        let text: String = row.get(2)?;
        if !cut.admits(text.len()) {
            break;
        }
        let mut frozen = read_frozen(&text, skipped)?;
        frozen.document.machine = machine;
        restrict(&mut frozen, options);
        held.push(Held {
            hour: row.get(0)?,
            revision: row.get(1)?,
            bytes: text.len(),
            frozen,
        });
    }
    Ok(held)
}

/// The inventories that changed and were not confirmed, oldest first, as many as one call hands out,
/// and how many more wait.
fn unpublished_inventories(conn: &Connection) -> Result<(Vec<InventoryExport>, usize), StoreError> {
    let mut statement = conn.prepare(&format!(
        "SELECT at, document FROM inventory WHERE exported = 0 ORDER BY id LIMIT {MOST_EXPORT_INVENTORIES}"
    ))?;
    let mut rows = statement.query([])?;
    let mut inventories = Vec::new();
    while let Some(row) = rows.next()? {
        let at: i64 = row.get(0)?;
        let document: String = row.get(1)?;
        inventories.push(InventoryExport {
            at: from_ms(at)?,
            inventory: serde_json::from_str(&document)?,
        });
    }
    let waiting: i64 = conn.query_row(
        "SELECT count(*) FROM inventory WHERE exported = 0",
        [],
        |row| row.get(0),
    )?;
    let waiting =
        usize::try_from(waiting).map_err(|_| StoreError::Corrupt("a negative count".to_owned()))?;
    let remaining = waiting.saturating_sub(inventories.len());
    Ok((inventories, remaining))
}

impl Store {
    /// Freezes what is new in the closed hours into documents, a bounded number of hours at a time, and
    /// returns the oldest documents that are still waiting to be published, with the inventories that
    /// changed.
    ///
    /// An hour is closed once `now` has reached its end. Data that arrives for an hour that was already
    /// exported, such as an event read late from a log, becomes the next revision of that hour. A session
    /// is exported when it has ended, in the hour it ended. Nothing is marked as published until
    /// [`Store::acknowledge`], so a crash in between returns the same documents again.
    ///
    /// One call hands out at most [`MOST_EXPORT_HOURS`] documents, about [`MOST_EXPORT_BYTES`] and
    /// [`MOST_EXPORT_INVENTORIES`] inventories, and freezes each hour in a transaction of its own, so a
    /// backlog of months never sits in memory or holds the database for long. [`Exports::remaining`] says
    /// how much waits; take again after acknowledging.
    ///
    /// `machine` is stamped on every document, including those frozen earlier, so a machine that was
    /// issued a new id publishes under the new one. The options are applied to every document each time
    /// it is handed out, so a document that was frozen while an option was on does not leave after the
    /// option is turned off.
    ///
    /// Entries that hold a name a newer version of hostspire added, such as a metric, are left out and
    /// counted in [`Exports::skipped`]. Pending rollups of such a metric are kept for that version.
    ///
    /// # Errors
    ///
    /// Fails when a time is out of range, SQLite fails, or a stored document cannot be read; nothing more
    /// is frozen then, and what was frozen before stays frozen and is handed out by the next call.
    pub fn take_exports(
        &mut self,
        machine: Uuid,
        now: OffsetDateTime,
        options: ExportOptions,
    ) -> Result<Exports, StoreError> {
        // An hour starting before this one has ended by `now`.
        let closed_before = floor(to_ms(now)?, HOUR_MS);
        // What is still in recent ticks has to be rollups before it can be exported.
        self.pack(now)?;
        let hours = candidate_hours(&self.conn, closed_before)?;
        let room = MOST_EXPORT_HOURS.saturating_sub(frozen_count(&self.conn)?);
        let processed = hours.len().min(room);
        let mut skipped = 0;
        if processed > 0 {
            let exported = exported_series(&self.conn, options)?;
            for hour in &hours[..processed] {
                self.freeze_hour(machine, *hour, &exported, options, &mut skipped)?;
            }
        }

        // One snapshot, so what is counted is what is handed out.
        let tx = self.conn.unchecked_transaction()?;
        let held = frozen_documents(&tx, machine, options, &mut skipped)?;
        let (inventories, inventories_remaining) = unpublished_inventories(&tx)?;
        let waiting = frozen_count(&tx)?;
        let remaining =
            waiting.saturating_sub(held.len()) + (hours.len() - processed) + inventories_remaining;
        Ok(Exports {
            hours: held
                .into_iter()
                .map(Held::into_export)
                .collect::<Result<_, _>>()?,
            inventories,
            remaining,
            skipped,
        })
    }

    /// Freezes one closed hour in a transaction of its own.
    fn freeze_hour(
        &mut self,
        machine: Uuid,
        hour: i64,
        exported: &HashMap<i64, Exported>,
        options: ExportOptions,
        skipped: &mut usize,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let revision = next_revision(&tx, hour)?;
        let frozen = hour_document(&tx, machine, hour, exported, options, skipped)?;
        if !is_empty(&frozen) {
            tx.execute(
                "INSERT INTO export_hour (hour, next_revision) VALUES (?1, ?2)
                 ON CONFLICT (hour) DO UPDATE SET next_revision = excluded.next_revision",
                (hour, revision + 1),
            )?;
            tx.execute(
                "INSERT INTO export_batch (hour, revision, document) VALUES (?1, ?2, ?3)",
                (hour, revision, serde_json::to_string(&frozen)?),
            )?;
        }
        clear_pending(&tx, hour)?;
        tx.commit()?;
        Ok(())
    }

    /// What [`Store::take_exports`] would hand out at `now`, without freezing, packing or confirming
    /// anything, so it also works on a store opened for reading only while the service writes.
    ///
    /// The answer is the one taking would give, in the same order and with the same revisions, so it is
    /// what the next publication writes, provided nothing is recorded in the meantime.
    ///
    /// # Errors
    ///
    /// Fails when a time is out of range, SQLite fails, or a stored document cannot be read.
    pub fn preview_exports(
        &self,
        machine: Uuid,
        now: OffsetDateTime,
        options: ExportOptions,
    ) -> Result<Exports, StoreError> {
        let closed_before = floor(to_ms(now)?, HOUR_MS);
        // One snapshot, so the frozen documents and the data still pending agree.
        let tx = self.conn.unchecked_transaction()?;
        let hours = candidate_hours(&tx, closed_before)?;
        let waiting = frozen_count(&tx)?;
        let room = MOST_EXPORT_HOURS.saturating_sub(waiting);
        let processed = hours.len().min(room);
        let mut skipped = 0;
        let mut held = frozen_documents(&tx, machine, options, &mut skipped)?;
        let mut fresh = 0;
        if processed > 0 {
            let exported = exported_series(&tx, options)?;
            for hour in &hours[..processed] {
                let revision = next_revision(&tx, *hour)?;
                let frozen = hour_document(&tx, machine, *hour, &exported, options, &mut skipped)?;
                if !is_empty(&frozen) {
                    fresh += 1;
                    held.push(Held {
                        hour: *hour,
                        revision,
                        bytes: serde_json::to_string(&frozen)?.len(),
                        frozen,
                    });
                }
            }
        }
        held.sort_by_key(|document| (document.hour, document.revision));
        let mut cut = Cut::default();
        let handed = held
            .iter()
            .take_while(|document| cut.admits(document.bytes))
            .count();
        held.truncate(handed);
        let (inventories, inventories_remaining) = unpublished_inventories(&tx)?;
        let remaining = (waiting + fresh).saturating_sub(handed)
            + (hours.len() - processed)
            + inventories_remaining;
        Ok(Exports {
            hours: held
                .into_iter()
                .map(Held::into_export)
                .collect::<Result<_, _>>()?,
            inventories,
            remaining,
            skipped,
        })
    }

    /// Confirms that documents were published, so they are not handed out again.
    ///
    /// `hours` are the hour and revision of each published hour document, and `inventories` the time of
    /// each published inventory. Unknown entries are ignored, which makes repeating a confirmation harmless.
    ///
    /// # Errors
    ///
    /// Fails when a time is out of range or SQLite fails, in which case nothing is confirmed.
    pub fn acknowledge(
        &mut self,
        hours: &[(OffsetDateTime, u32)],
        inventories: &[OffsetDateTime],
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (hour, revision) in hours {
            tx.execute(
                "DELETE FROM export_batch WHERE hour = ?1 AND revision = ?2",
                (floor(to_ms(*hour)?, HOUR_MS), *revision),
            )?;
        }
        for at in inventories {
            tx.execute(
                "UPDATE inventory SET exported = 1 WHERE at = ?1",
                [to_ms(*at)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The summary of this machine for `machine.json`, taken from the latest inventory. Fields the
    /// inventory does not have are empty.
    ///
    /// # Errors
    ///
    /// Fails when SQLite fails or the stored inventory cannot be read.
    pub fn machine_document(
        &self,
        machine: Uuid,
        display_name: &str,
        hostspire_version: &str,
    ) -> Result<MachineDocument, StoreError> {
        let inventory = self
            .latest_inventory()?
            .map(|(_, inventory)| inventory)
            .unwrap_or_default();
        let os = [
            Some(inventory.os.name.as_str()),
            inventory.os.version.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
        Ok(MachineDocument {
            format: SYNC_FORMAT,
            machine,
            display_name: display_name.to_owned(),
            os,
            cpu: inventory.cpu.model,
            gpus: inventory.gpus.into_iter().map(|gpu| gpu.name).collect(),
            hostspire_version: hostspire_version.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches an hour larger than the limit never being handed out, because an hour cannot be split,
    /// or a step that has no limit in bytes.
    #[test]
    fn a_step_admits_one_document_however_large_and_then_only_what_fits() {
        let mut alone = Cut::default();
        assert!(alone.admits(MOST_EXPORT_BYTES + 1));
        assert!(!alone.admits(1));

        let mut filled = Cut::default();
        assert!(filled.admits(MOST_EXPORT_BYTES - 10));
        assert!(filled.admits(10));
        assert!(!filled.admits(1));
    }
}
