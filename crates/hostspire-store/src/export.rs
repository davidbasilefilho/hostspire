//! Documents for the data repository: closed UTC hours, with late data as numbered revisions.
//!
//! Handing data out is a two-step exchange so a crash can neither lose nor repeat any of it.
//! [`Store::take_exports`] moves the data that is new since the last exchange into frozen hour
//! documents, in one transaction that also clears it from the pending state, and keeps the documents
//! until [`Store::acknowledge`] confirms they were published. Taking again before that returns the
//! same documents.

use std::collections::BTreeMap;

use rusqlite::{Transaction, TransactionBehavior};
use uuid::Uuid;

use super::blocks::decode_aggregates;
use super::instant::{HOUR_MS, floor, from_ms, to_ms};
use super::precision::dequantise;
use super::programs::{SessionExtras, record_from_row};
use super::records::event_from_row;
use super::series::SessionSeries;
use super::{
    Event, HourDocument, Inventory, MachineDocument, Metric, MinuteRollup, OffsetDateTime,
    SYNC_FORMAT, SeriesStats, Stats, Store, StoreError,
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

/// The minute rollups of the hour that are new since the last export, oldest minute first.
fn pending_minutes(
    tx: &Transaction<'_>,
    hour: i64,
    options: ExportOptions,
) -> Result<Vec<MinuteRollup>, StoreError> {
    let mut by_minute: BTreeMap<i64, Vec<SeriesStats>> = BTreeMap::new();
    let mut statement = tx.prepare(
        "SELECT s.metric, s.label, s.scale, p.data FROM rollup_pending p JOIN series s ON s.id = p.series
         WHERE p.hour = ?1",
    )?;
    let mut rows = statement.query([hour])?;
    while let Some(row) = rows.next()? {
        let (name, label, scale, data): (String, String, f64, Vec<u8>) =
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        let Some(metric) = Metric::from_name(&name) else {
            continue;
        };
        if is_process_metric(&name) && !options.include_processes {
            continue;
        }
        for aggregate in decode_aggregates(hour, &data)? {
            let stats = Stats {
                count: u64::try_from(aggregate.count)
                    .map_err(|_| StoreError::Corrupt("negative count".to_owned()))?,
                sum: aggregate.sum as f64 / scale,
                min: dequantise(aggregate.min, scale),
                max: dequantise(aggregate.max, scale),
            };
            let label = (!label.is_empty()).then(|| label.clone());
            by_minute
                .entry(aggregate.minute)
                .or_default()
                .push(SeriesStats {
                    metric,
                    label,
                    stats,
                    p95: None,
                });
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
    tx: &Transaction<'_>,
    machine: Uuid,
    hour: i64,
    options: ExportOptions,
) -> Result<Frozen, StoreError> {
    let end = hour + HOUR_MS;

    let minutes = pending_minutes(tx, hour, options)?;

    // A session leaves once, in the hour it ended, however many hours or days it lasted.
    let mut sessions = Vec::new();
    let mut session_details = Vec::new();
    let mut statement = tx.prepare(
        "SELECT session.*, session_series.data AS series FROM session
         LEFT JOIN session_series ON session_series.session = session.id
         WHERE exported = 0 AND ended_at >= ?1 AND ended_at < ?2 ORDER BY ended_at, id",
    )?;
    let mut rows = statement.query((hour, end))?;
    while let Some(row) = rows.next()? {
        let mut record = record_from_row(row)?;
        if !options.include_projects {
            record.session.activity.project = None;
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
    let mut statement = tx.prepare(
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

/// Clears everything of the hour from the pending state, so it is exported exactly once.
fn clear_pending(tx: &Transaction<'_>, hour: i64) -> Result<(), StoreError> {
    let end = hour + HOUR_MS;
    tx.execute("DELETE FROM rollup_pending WHERE hour = ?1", [hour])?;
    tx.execute(
        "UPDATE session SET exported = 1 WHERE exported = 0 AND ended_at >= ?1 AND ended_at < ?2",
        (hour, end),
    )?;
    tx.execute(
        "UPDATE event SET exported = 1 WHERE exported = 0 AND at >= ?1 AND at < ?2",
        (hour, end),
    )?;
    Ok(())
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

        let hours: Vec<i64> = {
            let mut statement = tx.prepare(
                "SELECT h FROM (
                     SELECT hour AS h FROM rollup_pending WHERE hour < ?1
                     UNION SELECT ended_at / ?2 * ?2 FROM session
                         WHERE exported = 0 AND ended_at IS NOT NULL AND ended_at < ?1
                     UNION SELECT at / ?2 * ?2 FROM event WHERE exported = 0 AND at < ?1
                 ) ORDER BY h",
            )?;
            let rows = statement.query_map((closed_before, HOUR_MS), |row| row.get(0))?;
            rows.collect::<Result<_, _>>()?
        };

        for hour in hours {
            let frozen = hour_document(&tx, machine, hour, options)?;
            let document = &frozen.document;
            if !(document.minutes.is_empty()
                && document.sessions.is_empty()
                && document.events.is_empty())
            {
                let revision: i64 = tx
                    .query_row(
                        "SELECT next_revision FROM export_hour WHERE hour = ?1",
                        [hour],
                        |row| row.get(0),
                    )
                    .or_else(|error| match error {
                        rusqlite::Error::QueryReturnedNoRows => Ok(0),
                        other => Err(other),
                    })?;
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
        }

        let mut exports = Exports::default();
        {
            let mut statement =
                tx.prepare("SELECT revision, document FROM export_batch ORDER BY hour, revision")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let revision: i64 = row.get(0)?;
                let frozen: String = row.get(1)?;
                let Frozen {
                    mut document,
                    session_details,
                } = serde_json::from_str(&frozen)?;
                document.machine = machine;
                exports.hours.push(HourExport {
                    revision: u32::try_from(revision)
                        .map_err(|_| StoreError::Corrupt("revision".to_owned()))?,
                    document,
                    session_details,
                });
            }
            let mut statement = tx
                .prepare("SELECT at, document FROM inventory WHERE exported = 0 ORDER BY at, id")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let at: i64 = row.get(0)?;
                let document: String = row.get(1)?;
                exports.inventories.push(InventoryExport {
                    at: from_ms(at)?,
                    inventory: serde_json::from_str(&document)?,
                });
            }
        }
        tx.commit()?;
        Ok(exports)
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
