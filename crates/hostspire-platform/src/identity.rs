//! What identifies the person and the machine, so that callers can remove it from text before it
//! is stored. It is never recorded itself.

use std::path::PathBuf;

use sysinfo::System;

/// The user names, home folders and host names of this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Identity {
    /// Account names, and the name of the home folder when it differs.
    pub user_names: Vec<String>,
    /// Home folders.
    pub home_dirs: Vec<PathBuf>,
    /// Names of this machine.
    pub host_names: Vec<String>,
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, value: T) {
    if !list.contains(&value) {
        list.push(value);
    }
}

fn from_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Reads the identity of the current session from the environment and the system. Short
/// strings (under three characters) are left out: removing them from text would damage it.
#[must_use]
pub fn identity() -> Identity {
    let mut identity = Identity::default();
    for name in ["USERNAME", "USER", "LOGNAME"] {
        if let Some(user) = from_env(name) {
            push_unique(&mut identity.user_names, user);
        }
    }
    let homes = [
        std::env::home_dir(),
        from_env("USERPROFILE").map(PathBuf::from),
        from_env("HOME").map(PathBuf::from),
    ];
    for home in homes
        .into_iter()
        .flatten()
        .filter(|home| home.is_absolute())
    {
        if let Some(folder) = home
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        {
            push_unique(&mut identity.user_names, folder);
        }
        push_unique(&mut identity.home_dirs, home);
    }
    for host in [
        System::host_name().ok(),
        from_env("COMPUTERNAME"),
        from_env("HOSTNAME"),
    ]
    .into_iter()
    .flatten()
    {
        push_unique(&mut identity.host_names, host.trim().to_owned());
    }
    identity.user_names.retain(|name| name.chars().count() >= 3);
    identity.host_names.retain(|name| name.chars().count() >= 3);
    identity
}
