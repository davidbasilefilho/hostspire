//! Choosing among what exists, by asking: the machine of the repository and the repository itself.
//!
//! These run only where a question may be asked. Where it may not, the commands that call them end
//! with a usage error that names the flag, as they did before they could ask.

use crate::cli::ask::Prompter;
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::model::Uuid;
use crate::sync::{
    Config as SyncConfig, Identity, MachineInfo, SyncError, Synchroniser, check_remote,
};

/// Where the data repository comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repository {
    /// A new private repository that the GitHub CLI makes, under this name.
    Create(String),
    /// A repository that exists, at this address.
    Address(String),
}

/// Whether `name` is `name` or `owner/name` with letters, digits, `.`, `_` and `-`, which is what
/// the GitHub CLI is given.
fn check_name(name: &str) -> Result<(), &'static str> {
    let plain = !name.is_empty()
        && !name.starts_with('-')
        && name.matches('/').count() <= 1
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
    if plain {
        Ok(())
    } else {
        Err("use `name` or `owner/name` with letters, digits, `.`, `_` and `-`")
    }
}

/// Whether `address` is one that hostspire may use, without repeating it.
fn check_address(address: &str) -> Result<(), &'static str> {
    match check_remote(address.trim()) {
        Ok(()) => Ok(()),
        Err(SyncError::InvalidRemote(reason)) => Err(reason),
        Err(_) => Err("the address is not accepted"),
    }
}

/// Asks for the name of the repository to make.
///
/// # Errors
///
/// [`CliError::Cancelled`] when the person cancels, and [`CliError::Io`] when the terminal fails.
pub fn repository_name(prompter: &mut dyn Prompter) -> Result<String, CliError> {
    Ok(prompter.text(
        "What should the repository be called?",
        "A private repository is made on GitHub with its command line, `gh`, under your account. Use `name` or `owner/name`.",
        &check_name,
    )?)
}

/// Asks for the address of the repository to use.
///
/// # Errors
///
/// As [`repository_name`].
pub fn repository_address(prompter: &mut dyn Prompter) -> Result<String, CliError> {
    let address = prompter.text(
        "What is the address of the repository?",
        "An empty private repository, or one that hostspire already uses: https://host/path, ssh://host/path or user@host:path. The address is never shown again.",
        &check_address,
    )?;
    Ok(address.trim().to_owned())
}

/// Asks whether to make a repository or to use one that exists, and then for its name or address.
///
/// # Errors
///
/// As [`repository_name`].
pub fn repository(prompter: &mut dyn Prompter) -> Result<Repository, CliError> {
    let options = [
        "Make a private repository with the GitHub CLI".to_owned(),
        "Use an address that I have".to_owned(),
    ];
    match prompter.select(
        "Which repository should hold the data?",
        "Several of your machines can share one private Git repository.",
        &options,
        0,
    )? {
        0 => Ok(Repository::Create(repository_name(prompter)?)),
        _ => Ok(Repository::Address(repository_address(prompter)?)),
    }
}

/// One machine of the repository, for a list: its name and its id.
fn machine_line(info: &MachineInfo, own: Option<Uuid>) -> String {
    let name = info.name.as_deref().unwrap_or("unnamed");
    let this = if own == Some(info.id) {
        ", this machine"
    } else {
        ""
    };
    format!("{name} ({}{this})", info.id)
}

/// Asks which machine of the repository `flag` is about, and gives its id.
///
/// # Errors
///
/// [`CliError::Usage`], naming `flag`, where nothing may be asked; [`CliError::Missing`] when
/// synchronisation is not set up or the repository has no machine; [`CliError::Sync`] when the
/// repository cannot be reached; and [`CliError::Cancelled`] when the person cancels.
pub fn machine(ctx: &Context, flag: &str) -> Result<Uuid, CliError> {
    let Some(mut prompter) = ctx.prompter() else {
        return Err(no_machine(flag));
    };
    let config = ctx.config()?;
    if config.sync.remote.is_empty() {
        return Err(CliError::missing(
            "synchronisation is not set up, so there are no other machines to read",
            "run `hostspire sync setup <address>` or `hostspire sync setup --create <name>`",
        ));
    }
    let synchroniser =
        Synchroniser::open(SyncConfig::new(ctx.paths.sync_dir(), &config.sync.remote))?;
    machine_of(ctx, &synchroniser, prompter.as_mut())
}

/// The error of a machine that was not named where nothing may be asked.
pub fn no_machine(flag: &str) -> CliError {
    CliError::usage(
        format!("{flag} needs the id of a machine"),
        "give an id that `hostspire sync machines` lists",
    )
}

/// As [`machine`], for a repository that is open and a question that may be asked.
///
/// # Errors
///
/// As [`machine`].
pub fn machine_of(
    ctx: &Context,
    synchroniser: &Synchroniser,
    prompter: &mut dyn Prompter,
) -> Result<Uuid, CliError> {
    ctx.interaction
        .working("Reading the machines of the repository...");
    let machines = synchroniser.machines()?;
    if machines.is_empty() {
        return Err(CliError::missing(
            "the repository has no machine yet",
            "`hostspire sync now` publishes this one",
        ));
    }
    let own = Identity::peek(ctx.paths.data_dir());
    let options: Vec<String> = machines
        .iter()
        .map(|info| machine_line(info, own))
        .collect();
    let at = prompter.select(
        "Which machine?",
        "The repository holds these machines.",
        &options,
        0,
    )?;
    Ok(machines[at].id)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: a repository name that starts with a dash or holds a space reaching the GitHub
    // CLI, which would read it as an option or as two words.
    #[test]
    fn a_repository_name_is_plain() {
        for refused in ["", "-d", "two words", "a/b/c", "name;rm"] {
            assert!(check_name(refused).is_err(), "{refused}");
        }
        for accepted in ["data", "me/hostspire-data", "a_b.c"] {
            assert!(check_name(accepted).is_ok(), "{accepted}");
        }
    }
}
