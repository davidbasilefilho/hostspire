//! Where game stores keep their data. Reading what is inside is portable and lives with the
//! callers; only finding the folders depends on the system.

use std::path::PathBuf;

use crate::os;

/// The folders of the game stores that are installed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameRoots {
    /// The Steam installation folder, which holds `steamapps/libraryfolders.vdf`.
    pub steam: Option<PathBuf>,
    /// The Epic Games Launcher folder of installed-game manifests (`*.item`).
    pub epic_manifests: Option<PathBuf>,
}

/// Finds the game stores on this machine.
#[must_use]
pub fn game_roots() -> GameRoots {
    os::game_roots()
}

/// The first of `candidates` that holds `steamapps`.
pub(crate) fn first_steam(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates
        .into_iter()
        .find(|path| path.join("steamapps").is_dir())
}

#[cfg(any(not(windows), test))]
/// Where Steam installs itself under a home folder on Linux and macOS.
pub(crate) fn steam_candidates_under(home: &std::path::Path) -> Vec<PathBuf> {
    vec![
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        home.join("Library/Application Support/Steam"),
    ]
}
