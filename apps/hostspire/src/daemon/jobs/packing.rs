//! Turning finished hours into compact blocks and deleting what is older than the retention.

use std::path::PathBuf;
use std::time::Duration;

use super::{PACKING, ensure_store, minutes};
use crate::config::Config;
use crate::daemon::blocking::Blocking;
use crate::daemon::job::{BoxFuture, Context, Job, JobError, JobSpec};
use crate::store::{PruneReport, RetentionPolicy, Store};

/// The longest a packing may take: the first one after a long stop packs many hours.
const LIMIT: Duration = Duration::from_secs(300);

/// The job that packs and prunes.
pub(super) struct Packing {
    spec: JobSpec,
    database: PathBuf,
    policy: RetentionPolicy,
    store: Blocking<Option<Store>>,
}

impl Packing {
    pub(super) fn new(database: PathBuf, config: &Config) -> Packing {
        Packing {
            spec: JobSpec {
                name: PACKING,
                interval: minutes(config.storage.pack_interval_minutes),
                limit: LIMIT,
                essential: false,
            },
            database,
            policy: config.retention(),
            store: Blocking::new(None),
        }
    }
}

impl Job for Packing {
    fn spec(&self) -> JobSpec {
        self.spec
    }

    fn step<'a>(&'a mut self, context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let now = context.clock.now();
            let database = self.database.clone();
            let policy = self.policy;
            let (packed, pruned) = self
                .store
                .run(move |slot| -> Result<(u64, PruneReport), JobError> {
                    let store = ensure_store(slot, &database)?;
                    let packed = store.pack(now)?;
                    let pruned = store.prune(now, &policy)?;
                    Ok((packed, pruned))
                })
                .await??;
            tracing::debug!(
                hours = packed,
                sample_blocks = pruned.sample_blocks,
                rollup_blocks = pruned.rollup_blocks,
                "packed and pruned",
            );
            if pruned.frozen_documents > 0 {
                tracing::info!(
                    documents = pruned.frozen_documents,
                    "data that was never published became older than the days it is kept, and was deleted",
                );
            }
            Ok(())
        })
    }
}
