//! How long raw samples and rollups are kept.

use rusqlite::TransactionBehavior;
use time::Duration;

use super::instant::{DAY_MS, HOUR_MS, to_ms};
use super::{OffsetDateTime, Store, StoreError};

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
}

impl Store {
    /// Deletes the sample and rollup blocks that lie wholly beyond what the policy keeps, relative to
    /// `now`. A sample block spans an hour and a rollup block a day, so data is kept for up to that much
    /// longer than the policy says, never shorter.
    ///
    /// Readings still in recent ticks are not touched; [`Store::pack`] turns them into blocks first.
    /// Rollups that were never handed to synchronisation are deleted with the rest once they are
    /// older than the policy.
    ///
    /// # Errors
    ///
    /// Fails when a time is out of range or SQLite fails, in which case nothing is deleted.
    pub fn prune(
        &mut self,
        now: OffsetDateTime,
        policy: &RetentionPolicy,
    ) -> Result<PruneReport, StoreError> {
        let (raw_before, rollups_before) = (to_ms(now - policy.raw)?, to_ms(now - policy.rollups)?);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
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
        tx.execute(
            "DELETE FROM rollup_pending WHERE hour <= ?1",
            [rollups_before.saturating_sub(HOUR_MS)],
        )?;
        tx.commit()?;
        Ok(PruneReport {
            sample_blocks: sample_blocks as u64,
            rollup_blocks: rollup_blocks as u64,
        })
    }
}
