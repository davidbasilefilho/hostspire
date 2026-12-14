//! One module for each command.

pub mod config;
pub mod doctor;
pub mod events;
pub mod export;
pub mod inventory;
pub mod mark;
pub mod report;
pub mod run;
pub mod service;
pub mod sessions;
pub mod setup;
pub mod status;
pub mod sync;
pub mod watch;

use crate::cli::error::CliError;
use crate::model::Metric;

/// The metric called `name`, such as `cpu.temp`.
///
/// # Errors
///
/// [`CliError::Usage`], listing every metric, when there is none of that name.
pub fn metric_named(name: &str) -> Result<Metric, CliError> {
    Metric::from_name(name.trim()).ok_or_else(|| {
        let names: Vec<&str> = Metric::ALL.iter().map(|metric| metric.name()).collect();
        CliError::usage(
            format!("`{name}` is not a metric"),
            format!("use one of {}", names.join(", ")),
        )
    })
}
