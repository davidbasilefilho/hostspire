//! What every command needs: where the files are, what time it is, and the database.

use std::io;

use time::OffsetDateTime;

use crate::cli::ask::{Interaction, Prompter};
use crate::cli::error::CliError;
use crate::config::Config;
use crate::paths::{Paths, replace_private};
use crate::store::{Lifecycle, Store};

/// How long the service may go without a heartbeat before it counts as not running. It writes one
/// every 5 seconds.
const ALIVE_SECONDS: f64 = 30.0;

/// The folders and the time of one run of a command.
#[derive(Debug, Clone)]
pub struct Context {
    /// Where hostspire keeps its files.
    pub paths: Paths,
    /// When the command started, which is the "now" of every period.
    pub now: OffsetDateTime,
    /// Whether and how the command may ask the person a question.
    pub interaction: Interaction,
}

impl Context {
    /// Where questions can be asked, or `None` when nothing may be asked: a script, a pipe, a
    /// terminal that cannot draw, or `--json`.
    #[must_use]
    pub fn prompter(&self) -> Option<Box<dyn Prompter>> {
        self.interaction.prompter()
    }

    /// The configuration, or the error that says what is wrong with the file.
    ///
    /// # Errors
    ///
    /// [`CliError::Config`] when the file cannot be read or used.
    pub fn config(&self) -> Result<Config, CliError> {
        Ok(Config::load(&self.paths)?)
    }

    /// The database opened for reading, which is safe while the service writes. `None` when there
    /// is no database yet, which means nothing was ever recorded.
    ///
    /// # Errors
    ///
    /// [`CliError::Store`] when the database exists and cannot be used.
    pub fn read_store(&self) -> Result<Option<Store>, CliError> {
        if !self.paths.database().is_file() {
            return Ok(None);
        }
        Ok(Some(Store::open_read_only(self.paths.database())?))
    }

    /// The database opened for writing, made when it does not exist.
    ///
    /// # Errors
    ///
    /// [`CliError::Io`] when the data folder cannot be made and [`CliError::Store`] when the
    /// database cannot be used.
    pub fn write_store(&self) -> Result<Store, CliError> {
        self.paths
            .create_private_folders()
            .map_err(|source| CliError::Io {
                action: "the data folder cannot be made; check that its parent is writable",
                source,
            })?;
        Ok(Store::open(self.paths.database())?)
    }

    /// Writes the configuration file, replacing it with every key and its documentation.
    ///
    /// # Errors
    ///
    /// [`CliError::Config`] when the configuration cannot be encoded and [`CliError::Io`] when the
    /// file cannot be written.
    pub fn save_config(&self, config: &Config) -> Result<(), CliError> {
        let text = config.to_toml()?;
        let io_error = |source: io::Error| CliError::Io {
            action: "the configuration cannot be written; check that its folder is writable",
            source,
        };
        self.paths.create_private_folders().map_err(io_error)?;
        // A new file is renamed over the old one, so a failure leaves the old configuration.
        replace_private(self.paths.config_file(), text.as_bytes()).map_err(io_error)
    }
}

/// What the database says about the service that writes it.
#[derive(Debug, Clone, Copy)]
pub struct Heartbeat {
    /// The state the service last stored and since when.
    pub state: Option<(Lifecycle, OffsetDateTime)>,
    /// When the service last said it was alive.
    pub at: Option<OffsetDateTime>,
}

impl Heartbeat {
    /// Reads the state and the heartbeat from the database.
    ///
    /// # Errors
    ///
    /// [`CliError::Store`] when the database cannot be read.
    pub fn read(store: &Store) -> Result<Heartbeat, CliError> {
        Ok(Heartbeat {
            state: store.state()?,
            at: store.heartbeat_at()?,
        })
    }

    /// Seconds since the last heartbeat.
    #[must_use]
    pub fn age(&self, now: OffsetDateTime) -> Option<f64> {
        self.at.map(|at| (now - at).as_seconds_f64().max(0.0))
    }

    /// Whether the service is running: it said it is alive a moment ago and has not said it stopped.
    #[must_use]
    pub fn alive(&self, now: OffsetDateTime) -> bool {
        let working = self
            .state
            .is_some_and(|(state, _)| state != Lifecycle::Stopped);
        working && self.age(now).is_some_and(|age| age <= ALIVE_SECONDS)
    }
}
