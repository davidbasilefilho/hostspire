//! The one place where logging is set up: a rotating file for the service, standard error for the
//! command line.
//!
//! Logs follow the privacy rules of the rest of hostspire: they never hold paths, command lines,
//! window titles or names. The code that logs an error text passes it through the redactor first,
//! and nothing here records where a message came from in a source file.

use std::io::IsTerminal;

use tracing::level_filters::LevelFilter;
use tracing_appender::rolling::{RollingFileAppender, Rotation};

use crate::collect::Redactor;
use crate::config::{Config, LogLevel};
use crate::paths::{Paths, create_private_dir};

/// The name of the log files: `hostspire.<date>.log`.
const FILE_PREFIX: &str = "hostspire";

/// Sends what the command line logs to standard error, more of it for each `-v`: warnings and
/// errors by default, then information, then debugging detail, then everything.
///
/// Calling it again, or after another logger was set up, changes nothing.
pub fn init_cli(verbosity: u8) {
    let level = match verbosity {
        0 => LevelFilter::WARN,
        1 => LevelFilter::INFO,
        2 => LevelFilter::DEBUG,
        _ => LevelFilter::TRACE,
    };
    let _ = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_target(false)
        .without_time()
        .try_init();
}

/// Sends what the service logs to a file in the log folder, one file a day, keeping the number of
/// days the configuration says. When the folder cannot be written the service logs to standard
/// error instead, so that it never stops for lack of a place to say why.
///
/// Panics that are not caught by a job are logged too, without their location. Calling it again, or
/// after another logger was set up, changes nothing.
pub fn init_daemon(paths: &Paths, config: &Config) {
    let level = level_filter(config.logging.level);
    let keep = usize::try_from(config.logging.keep_days).unwrap_or(usize::MAX);
    // The folder is created here so that a failure is a fallback, not a missing log. Only the user
    // opens it, which also closes the files in it.
    let folder = create_private_dir(&paths.log_dir());
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(FILE_PREFIX)
        .filename_suffix("log")
        .max_log_files(keep)
        .build(paths.log_dir());
    match (folder, appender) {
        (Ok(()), Ok(appender)) => {
            let _ = tracing_subscriber::fmt()
                .with_max_level(level)
                .with_writer(appender)
                .with_ansi(false)
                .try_init();
        }
        _ => {
            let _ = tracing_subscriber::fmt()
                .with_max_level(level)
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .try_init();
            tracing::warn!("the log folder cannot be written; logging to standard error");
        }
    }
    log_panics();
}

/// The level filter that a configured level stands for.
fn level_filter(level: LogLevel) -> LevelFilter {
    match level {
        LogLevel::Error => LevelFilter::ERROR,
        LogLevel::Warn => LevelFilter::WARN,
        LogLevel::Info => LevelFilter::INFO,
        LogLevel::Debug => LevelFilter::DEBUG,
        LogLevel::Trace => LevelFilter::TRACE,
    }
}

/// Replaces the default panic message, which names a source file and may quote a path, with a log
/// line that has neither.
fn log_panics() {
    let redactor = Redactor::for_this_machine();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .map(|text| (*text).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic without a message".to_owned());
        tracing::error!(reason = %redactor.text(&message), "a thread panicked");
    }));
}
