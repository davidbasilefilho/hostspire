//! `hostspire config path` and `hostspire config show`.

use serde_json::json;

use crate::cli::args::{ConfigArgs, ConfigCommand};
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::output::Output;

/// What stands for the address of the data repository where it is not shown. It is no address, so the
/// synchronisation refuses a file that this text was saved in, where an empty one would turn it off.
const HIDDEN: &str = "(set, not shown)";

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Config`] when the file cannot be used, and the errors of writing the result.
pub fn run(ctx: &Context, args: &ConfigArgs, out: &mut Output) -> Result<(), CliError> {
    let file = ctx.paths.config_file();
    let exists = file.is_file();
    let mut page = out.page();
    let mut notes = Vec::new();
    match &args.command {
        ConfigCommand::Path => {
            page.text(&file.display().to_string());
            if !exists {
                notes.push(
                    "There is no configuration file there yet, so every key has its default. `hostspire config show` prints them; save that text in the file to change them."
                        .to_owned(),
                );
            }
            let data = json!({
                "config_file": file.display().to_string(),
                "exists": exists,
                "data_dir": ctx.paths.data_dir().display().to_string(),
                "log_dir": ctx.paths.log_dir().display().to_string(),
                "database": ctx.paths.database().display().to_string(),
            });
            out.result("config path", ctx.now, &data, &page, &notes)
        }
        ConfigCommand::Show(show) => {
            let mut config = ctx.config()?;
            // This output is what people paste when they ask for help, and the address names them.
            if !config.sync.remote.is_empty() && !show.show_address {
                HIDDEN.clone_into(&mut config.sync.remote);
                notes.push(
                    "The address of the data repository is set and not shown. `hostspire config show --show-address` prints it."
                        .to_owned(),
                );
            }
            for line in config.to_toml()?.lines() {
                page.text(line);
            }
            if !exists {
                notes.push(
                    "There is no configuration file, so these are the defaults. `hostspire config path` says where to save a file."
                        .to_owned(),
                );
            }
            let data = json!({
                "config_file": file.display().to_string(),
                "exists": exists,
                "config": serde_json::to_value(&config)?,
            });
            out.result("config show", ctx.now, &data, &page, &notes)
        }
    }
}
