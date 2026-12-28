//! The hostspire service, the program that the system starts and keeps running.
//!
//! This executable only starts the daemon of the library. On Windows it is built without a console
//! window, so that starting the service never shows one. `hostspire service install` registers the
//! copy of this program that it places in the data folder; nobody runs it by hand except to check
//! its version.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::io::Write;
use std::process::ExitCode;

use hostspire::daemon::{VERSION, run_service};
use hostspire::exit::Exit;
use hostspire::paths::Paths;

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    match arguments.next() {
        None => {}
        Some(argument) if argument == "--version" && arguments.next().is_none() => {
            // The updater asks a copy of this program for its version before putting it in place.
            // A failure to write cannot be reported anywhere else, so it is left alone.
            let _ = writeln!(std::io::stdout(), "hostspired {VERSION}");
            return Exit::Success.into();
        }
        Some(_) => return Exit::Usage.into(),
    }
    match Paths::for_user() {
        Ok(paths) => run_service(paths).into(),
        Err(error) => {
            // No log folder is known, so standard error is the only place to say why. Starting
            // again would not find the folders either, so this is not a failure to retry.
            let _ = writeln!(std::io::stderr(), "hostspired: {error}");
            Exit::Storage.into()
        }
    }
}
