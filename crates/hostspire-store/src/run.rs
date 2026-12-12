//! Heartbeat and clean-shutdown flag, which tell how the previous run of the service ended.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use time::Duration;

use super::instant::{from_ms, to_ms};
use super::lifecycle::{Lifecycle, set_state};
use super::records::to_text;
use super::{Event, EventKind, OffsetDateTime, Severity, Store, StoreError};

/// Boot times are derived from the uptime and differ by a little between readings of the same boot.
const SAME_BOOT: Duration = Duration::minutes(2);

/// How the previous run of the service ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PreviousRun {
    /// The database has no earlier run.
    First,
    /// The service shut down cleanly.
    Clean,
    /// The service stopped without a clean shutdown while the machine stayed up, so it was killed.
    ServiceKilled {
        /// The last time the service reported being alive.
        last_heartbeat: OffsetDateTime,
    },
    /// The machine went down, through a crash or a power cut, while the service ran.
    MachineWentDown {
        /// The last time the service reported being alive.
        last_heartbeat: OffsetDateTime,
    },
}

pub(super) fn get_meta(tx: &Connection, key: &str) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?)
}

pub(super) fn set_meta(tx: &Connection, key: &str, value: &str) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        (key, value),
    )?;
    Ok(())
}

pub(super) fn get_ms(tx: &Connection, key: &str) -> Result<Option<i64>, StoreError> {
    get_meta(tx, key)?
        .map(|text| {
            text.parse()
                .map_err(|_| StoreError::Corrupt(format!("{key} is not a time")))
        })
        .transpose()
}

impl Store {
    /// Records that the service starts and reports how the previous run ended.
    ///
    /// In one transaction it also stores an `unclean_shutdown` event for the previous run when it did not
    /// shut down cleanly, keyed by its last heartbeat so it is stored once, and closes the sessions that
    /// were still open as interrupted at that heartbeat. `boot` is when the machine booted.
    ///
    /// # Errors
    ///
    /// Fails when a time is out of range or SQLite fails, in which case nothing changes.
    pub fn start_run(
        &mut self,
        now: OffsetDateTime,
        boot: OffsetDateTime,
    ) -> Result<PreviousRun, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let last_heartbeat = get_ms(&tx, "heartbeat")?;
        let clean = get_meta(&tx, "clean_shutdown")?;
        let previous_boot = get_ms(&tx, "boot")?;

        let previous = match (last_heartbeat, clean.as_deref()) {
            (None, _) => PreviousRun::First,
            (Some(_), Some("1")) => PreviousRun::Clean,
            (Some(ms), _) => {
                let last_heartbeat = from_ms(ms)?;
                let same_boot = previous_boot
                    .map(from_ms)
                    .transpose()?
                    .is_some_and(|previous| (previous - boot).abs() <= SAME_BOOT);
                if same_boot {
                    PreviousRun::ServiceKilled { last_heartbeat }
                } else {
                    PreviousRun::MachineWentDown { last_heartbeat }
                }
            }
        };

        if let PreviousRun::ServiceKilled { last_heartbeat }
        | PreviousRun::MachineWentDown { last_heartbeat } = previous
        {
            let machine_down = matches!(previous, PreviousRun::MachineWentDown { .. });
            let event = Event {
                key: format!("hostspire:unclean-shutdown:{}", to_ms(last_heartbeat)?),
                at: last_heartbeat,
                kind: EventKind::UncleanShutdown,
                severity: if machine_down {
                    Severity::Error
                } else {
                    Severity::Warning
                },
                source: "hostspire".to_owned(),
                summary: if machine_down {
                    "The machine went down without a clean shutdown".to_owned()
                } else {
                    "The hostspire service stopped without a clean shutdown while the machine stayed up".to_owned()
                },
                executable: None,
                session: None,
            };
            tx.execute(
                "INSERT INTO event (key, at, kind, severity, source, summary) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (key) DO NOTHING",
                (
                    &event.key,
                    to_ms(event.at)?,
                    to_text(&event.kind)?,
                    to_text(&event.severity)?,
                    &event.source,
                    &event.summary,
                ),
            )?;
            tx.execute(
                "UPDATE session SET ended_at = max(started_at, ?1), outcome = 'interrupted' WHERE outcome = 'open'",
                [to_ms(last_heartbeat)?],
            )?;
        }

        set_meta(&tx, "heartbeat", &to_ms(now)?.to_string())?;
        set_meta(&tx, "clean_shutdown", "0")?;
        set_state(&tx, Lifecycle::Starting, now)?;
        set_meta(&tx, "boot", &to_ms(boot)?.to_string())?;
        tx.commit()?;
        if !matches!(previous, PreviousRun::First | PreviousRun::Clean) {
            tracing::warn!(previous = ?previous, "the previous run did not shut down cleanly");
        }
        Ok(previous)
    }

    /// Records that the service is alive at `now`. Call it every few seconds.
    ///
    /// # Errors
    ///
    /// Fails when the time is out of range or SQLite fails.
    pub fn heartbeat(&mut self, now: OffsetDateTime) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        set_meta(&tx, "heartbeat", &to_ms(now)?.to_string())?;
        tx.commit()?;
        Ok(())
    }

    /// Records a clean shutdown at `now`, so the next start does not report a crash.
    ///
    /// # Errors
    ///
    /// Fails when the time is out of range or SQLite fails.
    pub fn finish_run(&mut self, now: OffsetDateTime) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        set_meta(&tx, "heartbeat", &to_ms(now)?.to_string())?;
        set_meta(&tx, "clean_shutdown", "1")?;
        set_state(&tx, Lifecycle::Stopped, now)?;
        tx.commit()?;
        Ok(())
    }
}
