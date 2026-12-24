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
    /// The lists of installed games of Legendary, the program that Heroic installs the games of Epic
    /// with (`installed.json`). Both can be installed, each with its own list.
    pub legendary: Vec<PathBuf>,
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

#[cfg(any(target_os = "linux", test))]
/// The lists of installed games of Legendary under a home folder on Linux: its own, that of Heroic
/// and that of Heroic from Flathub.
pub(crate) fn legendary_lists_under(home: &std::path::Path) -> Vec<PathBuf> {
    [
        ".config/legendary",
        ".config/heroic/legendaryConfig/legendary",
        ".var/app/com.heroicgameslauncher.hgl/config/heroic/legendaryConfig/legendary",
    ]
    .iter()
    .map(|folder| home.join(folder).join("installed.json"))
    .filter(|list| list.is_file())
    .collect()
}
