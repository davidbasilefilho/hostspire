//! Looking after new versions of hostspire.
//!
//! The service runs its own copy of the daemon, so it can notice that the installed command was
//! replaced, check that it runs, put it in place by renaming and ask to be restarted. With
//! `updates = "auto"` it also installs a new stable release by running `cargo binstall`, once a
//! day and never while a game or a build runs. This job only exists in the copy that the service
//! registers; a daemon started by hand does not touch the installed files.
//!
//! Looking for a release and installing it are not failures when they cannot be done: the machine
//! may be offline, so they are logged and tried again the next day. Only a swap that could not be
//! made is an error of the job, because it keeps a new version from running.
//!
//! A new copy that is in place starts when the service restarts, which waits until no game or
//! build runs, so that an update never splits a session in two.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use super::{Restart, UPDATES, ensure_store};
use crate::config::{Config, UpdateMode};
use crate::daemon::blocking::{Blocking, offload};
use crate::daemon::job::{BoxFuture, Context, Job, JobError, JobSpec};
use crate::daemon::supervisor::Sanitizer;
use crate::daemon::update::{self, Probe, RunVersion, UpdateError, Updater, updated_event};
use crate::model::Event;
use crate::store::Store;

/// How often the installed command is looked at: one look at a file's size and time.
const INTERVAL: Duration = Duration::from_secs(60);

/// The longest a step may take: it can wait for an installation.
const LIMIT: Duration = Duration::from_secs(20 * 60);

/// The job that looks after updates.
pub(super) struct Updates {
    spec: JobSpec,
    database: PathBuf,
    mode: UpdateMode,
    updater: Arc<Updater>,
    probe: Arc<dyn Probe>,
    busy: watch::Receiver<bool>,
    restart: mpsc::Sender<Restart>,
    sanitize: Sanitizer,
    store: Blocking<Option<Store>>,
    /// Events of updates that the store does not have yet.
    unrecorded: Vec<Event>,
    /// A new copy was put in place, and the service is to restart as soon as no game or build runs.
    restarting: bool,
}

fn failed(error: UpdateError) -> JobError {
    JobError::failed("the update could not be made", error)
}

impl Updates {
    pub(super) fn new(
        database: PathBuf,
        config: &Config,
        updater: Arc<Updater>,
        busy: watch::Receiver<bool>,
        restart: mpsc::Sender<Restart>,
        sanitize: Sanitizer,
    ) -> Updates {
        Updates {
            spec: JobSpec {
                name: UPDATES,
                interval: INTERVAL,
                limit: LIMIT,
                essential: false,
            },
            database,
            mode: config.updates,
            updater,
            probe: Arc::new(RunVersion),
            busy,
            restart,
            sanitize,
            store: Blocking::new(None),
            unrecorded: Vec::new(),
            restarting: false,
        }
    }

    /// Asks the life cycle to restart the service, unless a game or a build runs, which the
    /// restart would split in two sessions. It asks again at every step until the service ends.
    fn ask_to_restart(&self) {
        if !*self.busy.borrow() {
            let _ = self.restart.try_send(Restart);
        }
    }

    /// Stores the events of updates that are waiting.
    async fn store_events(&mut self) -> Result<(), JobError> {
        if self.unrecorded.is_empty() {
            return Ok(());
        }
        let events = self.unrecorded.clone();
        let database = self.database.clone();
        self.store
            .run(move |slot| -> Result<(), JobError> {
                ensure_store(slot, &database)?.record_events(&events, None)?;
                Ok(())
            })
            .await??;
        self.unrecorded.clear();
        Ok(())
    }

    /// Looks for the newest release and installs it, as far as the mode and the moment allow.
    async fn releases(&self, context: &Context) -> Result<(), JobError> {
        let now = context.clock.now();
        let auto = self.mode == UpdateMode::Auto;
        let busy = *self.busy.borrow();
        let updater = Arc::clone(&self.updater);
        let plan = offload(move || updater.plan(now, auto, busy)).await?;
        if !plan.lookup && plan.install.is_none() {
            return Ok(());
        }
        let cargo = update::cargo_program();
        if plan.lookup {
            let found = match update::latest_release(&cargo, self.updater.running()).await {
                Ok(found) => found,
                Err(error) => {
                    let error = (self.sanitize)(&error.to_string());
                    tracing::warn!(%error, "the newest release could not be looked up; trying again tomorrow");
                    None
                }
            };
            if let Some(version) = found
                .as_ref()
                .filter(|found| *found > self.updater.running())
            {
                tracing::info!(%version, "a newer release exists");
            }
            let updater = Arc::clone(&self.updater);
            offload(move || updater.record_lookup(now, found.as_ref()))
                .await?
                .map_err(failed)?;
        }
        if let Some(version) = plan.install {
            let updater = Arc::clone(&self.updater);
            offload(move || updater.record_install(now))
                .await?
                .map_err(failed)?;
            tracing::info!(%version, "installing the new release");
            match update::install_release(&cargo, &version).await {
                Ok(()) => tracing::info!(%version, "installed; the service switches to it shortly"),
                Err(error) => {
                    let error = (self.sanitize)(&error.to_string());
                    tracing::warn!(%error, "the release could not be installed; trying again tomorrow");
                }
            }
        }
        Ok(())
    }
}

impl Job for Updates {
    fn spec(&self) -> JobSpec {
        self.spec
    }

    fn step<'a>(&'a mut self, context: &'a Context) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            self.store_events().await?;
            if self.restarting {
                self.ask_to_restart();
                return Ok(());
            }
            let updater = Arc::clone(&self.updater);
            let probe = Arc::clone(&self.probe);
            let swapped = offload(move || updater.check_installed(probe.as_ref()))
                .await?
                .map_err(failed)?;
            if let Some(swapped) = swapped {
                tracing::info!(from = %swapped.from, to = %swapped.to, "a new version is in place; restarting to run it");
                self.unrecorded.push(updated_event(
                    &swapped.from,
                    &swapped.to,
                    context.clock.now(),
                ));
                self.restarting = true;
                self.store_events().await?;
                self.ask_to_restart();
                return Ok(());
            }
            if self.mode == UpdateMode::Off {
                return Ok(());
            }
            self.releases(context).await
        })
    }
}
