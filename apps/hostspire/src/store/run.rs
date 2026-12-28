//! Heartbeat and clean-shutdown flag, which tell how the previous run of the service ended.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use time::Duration;

use super::instant::{from_ms, to_ms};
use super::lifecycle::{Lifecycle, set_state};
use super::records::to_text;
use super::{Event, EventKind, OffsetDateTime, Severity, Store, StoreError};

/// Boot times are derived from the uptime and differ by a little between readings of the same boot.
const SAME_BOOT: Duration = Duration::minutes(2);

/// The source of the events that the store writes about its own runs.
const OWN_SOURCE: &str = "hostspire";

/// What a key of the event for a machine that went down starts with; it ends with the last heartbeat.
const MACHINE_DOWN_KEY: &str = "hostspire:unclean-shutdown:";

/// What a key of the event for a killed service starts with; it ends with the last heartbeat. It is
/// not a shutdown of the machine, so it never stands for one.
const SERVICE_KILLED_KEY: &str = "hostspire:service-killed:";

/// How long after the last heartbeat the system log may report the shutdown that stopped it, unless
/// it dates the entry when the machine starts again, however much later that is.
const REPORT_WINDOW: Duration = Duration::hours(24);

/// How far from the boot an entry about the previous shutdown may be dated: the log of the system
/// writes it while the machine starts.
const BOOT_SLACK: Duration = Duration::minutes(5);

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

/// Whether the system log already reported the shutdown after the heartbeat at `last_heartbeat`: an
/// `unclean_shutdown` event that is not the store's own, dated after the heartbeat and no later than a
/// few minutes after `boot`, and either within a day of the heartbeat or around the boot.
fn reported_by_system(
    tx: &Connection,
    last_heartbeat: OffsetDateTime,
    boot: OffsetDateTime,
) -> Result<bool, StoreError> {
    let found: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM event WHERE kind = ?1 AND source <> ?2 AND at >= ?3 AND at <= ?4
             AND (at <= ?5 OR at >= ?6) LIMIT 1",
            (
                to_text(&EventKind::UncleanShutdown)?,
                OWN_SOURCE,
                to_ms(last_heartbeat)?,
                to_ms(boot + BOOT_SLACK)?,
                to_ms(last_heartbeat + REPORT_WINDOW)?,
                to_ms(boot - BOOT_SLACK)?,
            ),
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Decides whether an event may be stored, for the one shutdown that two sources can report: the
/// store writes an `unclean_shutdown` event itself when a run did not end cleanly and the machine
/// went down, and the log of the system reports the same shutdown, with more to say about it.
///
/// The event of the system replaces the store's own while that was not published yet, and is left
/// out when it was, so one event stands for the shutdown, whichever was stored first. Any other event
/// may be stored. An event of the system stands for the shutdown of the present boot when it is dated
/// after the last heartbeat of the store's own event and a few minutes after the boot at most, and
/// either within a day of that heartbeat or around the boot, when the store's own event is about the
/// shutdown before this boot. A killed service is no shutdown of the machine and never takes part.
pub(super) fn settle_shutdown(tx: &Connection, event: &Event) -> Result<bool, StoreError> {
    if event.kind != EventKind::UncleanShutdown || event.source == OWN_SOURCE {
        return Ok(true);
    }
    let Some(boot) = get_ms(tx, "boot")?.map(from_ms).transpose()? else {
        return Ok(true);
    };
    if event.at > boot + BOOT_SLACK {
        return Ok(true);
    }
    // The machine may have been off for days, and the log may date its entry when it starts again.
    // Only the event that this boot's start stored is looked for that far back.
    let of_this_boot = get_meta(tx, "down_before")?.filter(|_| event.at >= boot - BOOT_SLACK);
    let own: Option<(String, bool)> = tx
        .query_row(
            "SELECT key, exported FROM event
             WHERE key LIKE ?1 AND at <= ?2 AND (at >= ?3 OR key = ?4)
             ORDER BY at DESC LIMIT 1",
            (
                format!("{MACHINE_DOWN_KEY}%"),
                to_ms(event.at)?,
                to_ms(event.at - REPORT_WINDOW)?,
                of_this_boot,
            ),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match own {
        None => Ok(true),
        Some((_, true)) => Ok(false),
        Some((key, false)) => {
            tx.execute("DELETE FROM event WHERE key = ?1", [key])?;
            Ok(true)
        }
    }
}

impl Store {
    /// Records that the service starts and reports how the previous run ended.
    ///
    /// In one transaction it also stores an `unclean_shutdown` event for the previous run when it did not
    /// shut down cleanly, keyed by its last heartbeat so it is stored once, and closes the sessions that
    /// were still open as interrupted at that heartbeat. `boot` is when the machine booted.
    ///
    /// This is the only place that detects a shutdown that was not clean. When the log of the system
    /// reports the same shutdown, in an event that [`Store::record_events`] stores before or after, one
    /// event stands for it: the system's, which knows more, unless the store's own was published already.
    /// A killed service is told apart, has its own event, and is never taken for the shutdown of the
    /// machine.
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

        let same_boot = previous_boot
            .map(from_ms)
            .transpose()?
            .is_some_and(|previous| (previous - boot).abs() <= SAME_BOOT);

        let previous = match (last_heartbeat, clean.as_deref()) {
            (None, _) => PreviousRun::First,
            (Some(_), Some("1")) => PreviousRun::Clean,
            (Some(ms), _) => {
                let last_heartbeat = from_ms(ms)?;
                if same_boot {
                    PreviousRun::ServiceKilled { last_heartbeat }
                } else {
                    PreviousRun::MachineWentDown { last_heartbeat }
                }
            }
        };

        // The key of the event about the shutdown before this boot lasts as long as the boot.
        if !same_boot {
            tx.execute("DELETE FROM meta WHERE key = 'down_before'", [])?;
        }

        if let PreviousRun::ServiceKilled { last_heartbeat }
        | PreviousRun::MachineWentDown { last_heartbeat } = previous
        {
            let machine_down = matches!(previous, PreviousRun::MachineWentDown { .. });
            let event = Event {
                key: format!(
                    "{}{}",
                    if machine_down {
                        MACHINE_DOWN_KEY
                    } else {
                        SERVICE_KILLED_KEY
                    },
                    to_ms(last_heartbeat)?
                ),
                at: last_heartbeat,
                kind: EventKind::UncleanShutdown,
                severity: if machine_down {
                    Severity::Error
                } else {
                    Severity::Warning
                },
                source: OWN_SOURCE.to_owned(),
                summary: if machine_down {
                    "The machine went down without a clean shutdown".to_owned()
                } else {
                    "The hostspire service stopped without a clean shutdown while the machine stayed up".to_owned()
                },
                executable: None,
                session: None,
            };
            // The log of the system may have reported the shutdown of the machine already, with more
            // to say about it; one event stands for it.
            let reported = machine_down && reported_by_system(&tx, last_heartbeat, boot)?;
            if !reported {
                if machine_down {
                    set_meta(&tx, "down_before", &event.key)?;
                }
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
            }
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
