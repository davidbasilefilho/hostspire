//! The GitHub CLI, used for one thing: making a private repository on request (`sync setup --create`).
//!
//! `gh` does its own network calls and has no time limit of its own, so it runs under the same
//! [`Cancel`] token as git.

use std::path::Path;
use std::process::Command;

use super::SyncError;
use super::git::{Cancel, Input, Output, detach, exec};
use super::redact::redact;
use super::remote::check_remote;

fn run(gh: &Path, args: &[&str], cancel: &Cancel) -> Result<Output, SyncError> {
    let mut command = Command::new(gh);
    command
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_SPINNER_DISABLED", "1")
        .env("NO_COLOR", "1");
    detach(&mut command);
    exec(command, Input::None, cancel)
}

/// The last line that is an address, which is what `gh` prints for a created repository.
fn address(text: &str) -> Option<String> {
    text.lines()
        .rev()
        .map(str::trim)
        .find(|line| line.starts_with("https://"))
        .map(str::to_owned)
}

/// Makes a private repository on GitHub with `gh`, never a public one, and gives its address.
///
/// `name` is `name` or `owner/name`.
///
/// # Errors
///
/// [`SyncError::Hosting`] when the name is not plain, `gh` is missing or not signed in, or it
/// refuses; [`SyncError::Cancelled`] when the token was cancelled.
pub fn create_private_repository(
    gh: &Path,
    name: &str,
    cancel: &Cancel,
) -> Result<String, SyncError> {
    let plain = !name.is_empty()
        && !name.starts_with('-')
        && name.matches('/').count() <= 1
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
    if !plain {
        return Err(SyncError::Hosting {
            what: "the repository name must be `name` or `owner/name` with letters, digits, `.`, `_` and `-`",
            detail: String::new(),
        });
    }
    let output = match run(gh, &["repo", "create", name, "--private"], cancel) {
        Ok(output) => output,
        Err(SyncError::ProgramMissing) => {
            return Err(SyncError::Hosting {
                what: "the GitHub CLI (gh) was not found; install it and sign in with `gh auth login`",
                detail: String::new(),
            });
        }
        Err(error) => return Err(error),
    };
    if !output.success() {
        return Err(SyncError::Hosting {
            what: "the GitHub CLI could not create the repository; sign in with `gh auth login` and try again",
            detail: redact(&output.stderr),
        });
    }
    let url = address(&output.text()).ok_or(SyncError::Hosting {
        what: "the GitHub CLI did not say where the repository is",
        detail: String::new(),
    })?;
    check_remote(&url)?;
    Ok(url)
}
