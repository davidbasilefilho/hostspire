//! Events, inventory history and collector cursors.

use rusqlite::{OptionalExtension, Row, TransactionBehavior};
use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;

use super::instant::{from_ms, to_ms};
use super::{Event, EventKind, Inventory, OffsetDateTime, Severity, Store, StoreError};

/// What storing an inventory did.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum InventoryRecord {
    /// The first inventory of this database.
    First,
    /// Identical to the latest one, so nothing was stored.
    Unchanged,
    /// Different from the latest one, which is returned so the caller can describe the change.
    Changed {
        /// The inventory it replaces.
        previous: Box<Inventory>,
    },
}

/// Text of a unit enum as the model serialises it, so the database and the documents agree.
pub(super) fn to_text<T: Serialize>(value: &T) -> Result<String, StoreError> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(text) => Ok(text),
        other => Err(StoreError::Corrupt(format!("{other} is not a name"))),
    }
}

pub(super) fn from_text<T: DeserializeOwned>(text: &str) -> Result<T, StoreError> {
    Ok(serde_json::from_value(serde_json::Value::String(
        text.to_owned(),
    ))?)
}

pub(super) fn event_from_row(row: &Row<'_>) -> Result<Event, StoreError> {
    let kind: String = row.get("kind")?;
    let severity: String = row.get("severity")?;
    let session: Option<String> = row.get("session")?;
    Ok(Event {
        key: row.get("key")?,
        at: from_ms(row.get("at")?)?,
        kind: from_text::<EventKind>(&kind)?,
        severity: from_text::<Severity>(&severity)?,
        source: row.get("source")?,
        summary: row.get("summary")?,
        executable: row.get("executable")?,
        session: session
            .map(|text| {
                Uuid::parse_str(&text).map_err(|error| StoreError::Corrupt(error.to_string()))
            })
            .transpose()?,
    })
}

impl Store {
    /// Stores events that are not stored yet, recognised by their key, and optionally moves a collector's
    /// cursor in the same transaction, so a crash can never advance the cursor past events that were not
    /// stored. Returns how many events were new.
    ///
    /// `cursor` is the collector name and its new position.
    ///
    /// # Errors
    ///
    /// Fails when a time is out of range or SQLite fails, in which case neither the events nor the cursor change.
    pub fn record_events(
        &mut self,
        events: &[Event],
        cursor: Option<(&str, &str)>,
    ) -> Result<usize, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut added = 0;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO event (key, at, kind, severity, source, summary, executable, session)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT (key) DO NOTHING",
            )?;
            for event in events {
                added += insert.execute((
                    &event.key,
                    to_ms(event.at)?,
                    to_text(&event.kind)?,
                    to_text(&event.severity)?,
                    &event.source,
                    &event.summary,
                    &event.executable,
                    event.session.map(|id| id.to_string()),
                ))?;
            }
        }
        if let Some((collector, value)) = cursor {
            set_cursor(&tx, collector, value)?;
        }
        tx.commit()?;
        Ok(added)
    }

    /// Where a collector resumes reading, if it ever stored a position.
    ///
    /// # Errors
    ///
    /// Fails when SQLite fails.
    pub fn cursor(&self, collector: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM cursor WHERE collector = ?1",
                [collector],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Stores where a collector resumes reading.
    ///
    /// # Errors
    ///
    /// Fails when SQLite fails.
    pub fn set_cursor(&mut self, collector: &str, value: &str) -> Result<(), StoreError> {
        set_cursor(&self.conn, collector, value)
    }

    /// Stores the inventory when it differs from the latest one, so the history holds only changes.
    ///
    /// Inventories closer than a second apart are not told apart by the data repository, so record at most
    /// one per second.
    ///
    /// # Errors
    ///
    /// Fails when the time is out of range or SQLite fails.
    pub fn record_inventory(
        &mut self,
        at: OffsetDateTime,
        inventory: &Inventory,
    ) -> Result<InventoryRecord, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let latest: Option<String> = tx
            .query_row(
                "SELECT document FROM inventory ORDER BY at DESC, id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let outcome = match latest {
            None => InventoryRecord::First,
            Some(document) => {
                let previous: Inventory = serde_json::from_str(&document)?;
                if previous == *inventory {
                    return Ok(InventoryRecord::Unchanged);
                }
                InventoryRecord::Changed {
                    previous: Box::new(previous),
                }
            }
        };
        tx.execute(
            "INSERT INTO inventory (at, document) VALUES (?1, ?2)",
            (to_ms(at)?, serde_json::to_string(inventory)?),
        )?;
        tx.commit()?;
        Ok(outcome)
    }

    /// The latest inventory and when it was recorded.
    ///
    /// # Errors
    ///
    /// Fails when SQLite fails or a stored document cannot be read.
    pub fn latest_inventory(&self) -> Result<Option<(OffsetDateTime, Inventory)>, StoreError> {
        let row: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT at, document FROM inventory ORDER BY at DESC, id DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        row.map(|(at, document)| Ok((from_ms(at)?, serde_json::from_str(&document)?)))
            .transpose()
    }

    /// Every recorded inventory, oldest first.
    ///
    /// # Errors
    ///
    /// Fails when SQLite fails or a stored document cannot be read.
    pub fn inventory_history(&self) -> Result<Vec<(OffsetDateTime, Inventory)>, StoreError> {
        let mut statement = self
            .conn
            .prepare("SELECT at, document FROM inventory ORDER BY at, id")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut history = Vec::new();
        for row in rows {
            let (at, document) = row?;
            history.push((from_ms(at)?, serde_json::from_str(&document)?));
        }
        Ok(history)
    }
}

fn set_cursor(conn: &rusqlite::Connection, collector: &str, value: &str) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO cursor (collector, value) VALUES (?1, ?2)
         ON CONFLICT (collector) DO UPDATE SET value = excluded.value",
        (collector, value),
    )?;
    Ok(())
}
