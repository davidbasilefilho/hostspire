//! How long raw samples and rollups are kept.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use time::Duration;

use super::instant::{DAY_MS, HOUR_MS, from_ms, to_ms};
use super::{OffsetDateTime, Store, StoreError};

/// How many different hours of readings the store needs before it believes the clock enough to delete
/// anything by it. A clock that jumps ahead writes a few hours at most before someone notices; a day
/// of readings is what shows that the new time is the real one.
const TRUSTED_HOURS: i64 = 24;

/// How long data is kept. Sessions, events and inventory are always kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPolicy {
    /// Age after which raw samples are deleted.
    pub raw: Duration,
    /// Age after which minute rollups are deleted.
    pub rollups: Duration,
}

impl Default for RetentionPolicy {
    /// Raw samples for 7 days and minute rollups for 400 days.
    fn default() -> RetentionPolicy {
        RetentionPolicy {
            raw: Duration::days(7),
            rollups: Duration::days(400),
        }
    }
}

/// What a pruning pass deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Sample blocks deleted, each one series over one UTC hour.
    pub sample_blocks: u64,
    /// Rollup blocks deleted, each one series over one UTC day.
    pub rollup_blocks: u64,
    /// Hour documents deleted that were frozen for synchronisation and never confirmed as published.
    pub frozen_documents: u64,
}

/// The start of the hour that is the `TRUSTED_HOURS`th newest of those that hold readings, which is the
/// latest moment the store has seen a whole day of readings up to. `None` while there are fewer hours.
fn believed_now(conn: &Connection) -> Result<Option<i64>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT h FROM (
                 SELECT hour AS h FROM packed_hour
                 UNION SELECT at / ?1 * ?1 FROM tick
             ) ORDER BY h DESC LIMIT 1 OFFSET ?2",
            (HOUR_MS, TRUSTED_HOURS - 1),
            |row| row.get(0),
        )
        .optional()?)
}

impl Store {
    /// Deletes the sample and rollup blocks that lie wholly beyond what the policy keeps, relative to
    /// `now`. A sample block spans an hour and a rollup block a day, so data is kept for up to that much
    /// longer than the policy says, never shorter.
    ///
    /// `now` is not taken on trust, because a clock that jumps ahead, from a flat battery or a wrong
    /// time zone setting, would otherwise delete the whole history in one pass. Age is measured from the
    /// start of the 24th newest hour that holds readings, or from `now` when that is earlier. So a clock
    /// that jumps ahead deletes nothing until a day of readings was stored at the new time, and a
    /// machine that was off for months prunes again after it has run for a day. With fewer than 24
    /// hours of readings, nothing is deleted.
    ///
    /// Readings still in recent ticks are not touched; [`Store::pack`] turns them into blocks first.
    /// Rollups and hour documents that were never handed to synchronisation, or never confirmed, are
    /// deleted with the rest once they are older than the policy, so the database stays bounded when
    /// synchronisation is off or stuck.
    ///
    /// # Errors
    ///
    /// Fails when a time is out of range or SQLite fails, in which case nothing is deleted.
    pub fn prune(
        &mut self,
        now: OffsetDateTime,
        policy: &RetentionPolicy,
    ) -> Result<PruneReport, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(believed) = believed_now(&tx)? else {
            return Ok(PruneReport::default());
        };
        let now = now.min(from_ms(believed)?);
        let (raw_before, rollups_before) = (to_ms(now - policy.raw)?, to_ms(now - policy.rollups)?);
        let sample_blocks = tx.execute(
            "DELETE FROM sample_block WHERE hour <= ?1",
            [raw_before.saturating_sub(HOUR_MS)],
        )?;
        tx.execute(
            "DELETE FROM packed_hour WHERE hour <= ?1",
            [raw_before.saturating_sub(HOUR_MS)],
        )?;
        let rollup_blocks = tx.execute(
            "DELETE FROM rollup_block WHERE day <= ?1",
            [rollups_before.saturating_sub(DAY_MS)],
        )?;
        // Without synchronisation nothing else ever takes these away.
        let old_hours = rollups_before.saturating_sub(HOUR_MS);
        tx.execute("DELETE FROM rollup_pending WHERE hour <= ?1", [old_hours])?;
        let frozen_documents =
            tx.execute("DELETE FROM export_batch WHERE hour <= ?1", [old_hours])?;
        tx.execute("DELETE FROM export_hour WHERE hour <= ?1", [old_hours])?;
        tx.commit()?;
        Ok(PruneReport {
            sample_blocks: sample_blocks as u64,
            rollup_blocks: rollup_blocks as u64,
            frozen_documents: frozen_documents as u64,
        })
    }
}
