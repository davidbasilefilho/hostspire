//! Documents for the data repository: closed UTC hours, with late data as numbered revisions.
//!
//! Handing data out is a two-step exchange so a crash can neither lose nor repeat any of it.
//! [`Store::take_exports`] moves the data that is new since the last exchange into frozen hour
//! documents, in one transaction that also clears it from the pending state, and keeps the documents
//! until [`Store::acknowledge`] confirms they were published. Taking again before that returns the
//! same documents. [`Store::preview_exports`] shows what the next taking would hand out and changes nothing.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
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

/// An inventory that changed, ready to be published.
#[derive(Debug, Clone, PartialEq)]
pub struct InventoryExport {
    /// When it was recorded.
    pub at: OffsetDateTime,
    /// What the machine was.
    pub inventory: Inventory,
}

/// Everything waiting to be published.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Exports {
    /// Hour documents, oldest first.
    pub hours: Vec<HourExport>,
    /// Inventories, oldest first.
    pub inventories: Vec<InventoryExport>,
}

fn is_process_metric(name: &str) -> bool {
    name.starts_with("process.")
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
/// Exporting packs first, so then no tick of a closed hour is left and only the preview meets them.
fn pending_minutes(
    conn: &Connection,
    hour: i64,
    exported: &HashMap<i64, Exported>,
) -> Result<Vec<MinuteRollup>, StoreError> {
    let mut by_minute: BTreeMap<i64, Vec<SeriesStats>> = BTreeMap::new();
    let mut add = |series: &Exported, minute: &Aggregate| -> Result<(), StoreError> {
        by_minute
            .entry(minute.minute)
            .or_default()
            .push(SeriesStats {
                metric: series.metric,
                label: series.label.clone(),
                stats: minute.stats(series.scale)?,
                p95: None,
            });
        Ok(())
    };

    let mut statement = conn.prepare("SELECT series, data FROM rollup_pending WHERE hour = ?1")?;
    let mut rows = statement.query([hour])?;
    while let Some(row) = rows.next()? {
        let (id, data): (i64, Vec<u8>) = (row.get(0)?, row.get(1)?);
        if let Some(series) = exported.get(&id) {
            for minute in decode_aggregates(hour, &data)? {
                add(series, &minute)?;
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
        if let Some(series) = exported.get(&id) {
            for minute in aggregate(&points)? {
                add(series, &minute)?;
            }
        }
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

fn hour_document(
    conn: &Connection,
    machine: Uuid,
    hour: i64,
    exported: &HashMap<i64, Exported>,
    options: ExportOptions,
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
        let mut record = record_from_row(row)?;
        if !options.include_projects {
            record.session.activity.project = None;
            record.detail.program = without_project(record.detail.program);
        }
        let series: Option<Vec<u8>> = row.get("series")?;
        record.detail.series = series
            .map(|data| SessionSeries::decode(&data))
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
        events.push(event_from_row(row)?);
    }

    Ok(Frozen {
        document: HourDocument {
            format: SYNC_FORMAT,
            machine,
            hour: from_ms(hour)?,
            minutes,
            sessions,
            events,
        },
        session_details,
    })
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

/// Clears everything of the hour from the pending state, so it is exported exactly once.
fn clear_pending(conn: &Connection, hour: i64) -> Result<(), StoreError> {
    let end = hour + HOUR_MS;
    conn.execute("DELETE FROM rollup_pending WHERE hour = ?1", [hour])?;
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

/// The document an hour would freeze now, with the revision it would get.
struct Candidate {
    hour: i64,
    revision: i64,
    frozen: Frozen,
}

impl Candidate {
    /// Whether there is nothing to publish for the hour, which happens when all that was pending
    /// is data that does not leave the machine.
    fn is_empty(&self) -> bool {
        let document = &self.frozen.document;
        document.minutes.is_empty() && document.sessions.is_empty() && document.events.is_empty()
    }
}

/// What the closed hours would freeze, oldest hour first. Reads only, so the same answer serves
/// taking the exports and previewing them.
fn candidates(
    conn: &Connection,
    machine: Uuid,
    closed_before: i64,
    options: ExportOptions,
) -> Result<Vec<Candidate>, StoreError> {
    let hours: Vec<i64> = {
        let mut statement = conn.prepare(
            "SELECT h FROM (
                 SELECT hour AS h FROM rollup_pending WHERE hour < ?1
                 UNION SELECT at / ?2 * ?2 FROM tick WHERE at < ?1
                 UNION SELECT ended_at / ?2 * ?2 FROM session
                     WHERE exported = 0 AND ended_at IS NOT NULL AND ended_at < ?1
                 UNION SELECT at / ?2 * ?2 FROM event WHERE exported = 0 AND at < ?1
             ) ORDER BY h",
        )?;
        let rows = statement.query_map((closed_before, HOUR_MS), |row| row.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    let exported = exported_series(conn, options)?;
    hours
        .into_iter()
        .map(|hour| {
            let revision: Option<i64> = conn
                .query_row(
                    "SELECT next_revision FROM export_hour WHERE hour = ?1",
                    [hour],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(Candidate {
                hour,
                revision: revision.unwrap_or(0),
                frozen: hour_document(conn, machine, hour, &exported, options)?,
            })
        })
        .collect()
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

/// The documents frozen and not yet confirmed, oldest first, stamped with `machine`.
fn frozen_documents(conn: &Connection, machine: Uuid) -> Result<Vec<HourExport>, StoreError> {
    let mut statement =
        conn.prepare("SELECT revision, document FROM export_batch ORDER BY hour, revision")?;
    let mut rows = statement.query([])?;
    let mut hours = Vec::new();
    while let Some(row) = rows.next()? {
        let revision: i64 = row.get(0)?;
        let frozen: String = row.get(1)?;
        let Frozen {
            mut document,
            session_details,
        } = serde_json::from_str(&frozen)?;
        document.machine = machine;
        hours.push(export_of(revision, document, session_details)?);
    }
    Ok(hours)
}

/// The inventories that changed and were not confirmed, oldest first.
fn unpublished_inventories(conn: &Connection) -> Result<Vec<InventoryExport>, StoreError> {
    let mut statement =
        conn.prepare("SELECT at, document FROM inventory WHERE exported = 0 ORDER BY at, id")?;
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
    Ok(inventories)
}

impl Store {
    /// Freezes what is new in the closed hours into documents and returns every document that is
    /// still waiting to be published, with the inventories that changed.
    ///
    /// An hour is closed once `now` has reached its end. Data that arrives for an hour that was already
    /// exported, such as an event read late from a log, becomes the next revision of that hour. A session
    /// is exported when it has ended, in the hour it ended. Nothing is marked as published until
    /// [`Store::acknowledge`], so a crash in between returns the same documents again.
    ///
    /// `machine` is stamped on every document, including those frozen earlier, so a machine that was
    /// issued a new id publishes under the new one.
    ///
    /// # Errors
    ///
    /// Fails when a time is out of range, SQLite fails, or a stored document cannot be read; nothing is frozen then.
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
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        for candidate in candidates(&tx, machine, closed_before, options)? {
            if !candidate.is_empty() {
                tx.execute(
                    "INSERT INTO export_hour (hour, next_revision) VALUES (?1, ?2)
                     ON CONFLICT (hour) DO UPDATE SET next_revision = excluded.next_revision",
                    (candidate.hour, candidate.revision + 1),
                )?;
                tx.execute(
                    "INSERT INTO export_batch (hour, revision, document) VALUES (?1, ?2, ?3)",
                    (
                        candidate.hour,
                        candidate.revision,
                        serde_json::to_string(&candidate.frozen)?,
                    ),
                )?;
            }
            clear_pending(&tx, candidate.hour)?;
        }

        let exports = Exports {
            hours: frozen_documents(&tx, machine)?,
            inventories: unpublished_inventories(&tx)?,
        };
        tx.commit()?;
        Ok(exports)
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
        let mut hours = frozen_documents(&tx, machine)?;
        for candidate in candidates(&tx, machine, closed_before, options)? {
            if !candidate.is_empty() {
                let Frozen {
                    document,
                    session_details,
                } = candidate.frozen;
                hours.push(export_of(candidate.revision, document, session_details)?);
            }
        }
        hours.sort_by_key(|export| (export.document.hour, export.revision));
        Ok(Exports {
            hours,
            inventories: unpublished_inventories(&tx)?,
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
