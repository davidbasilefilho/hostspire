//! What an executable says about itself.

use std::path::Path;

use crate::os;

/// The product an executable belongs to, as its own metadata states it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecutableInfo {
    /// Product name, such as `Example Game`. Only Windows executables carry one.
    pub product_name: Option<String>,
    /// Product or file version, such as `1.2.3.4`.
    pub version: Option<String>,
}

/// Reads the product name and version of the executable at `path`. A file that is missing, not
/// an executable or without metadata yields an empty result; callers fall back to the file name.
#[must_use]
pub fn executable_info(path: &Path) -> ExecutableInfo {
    os::executable_info(path)
}

/// The file names under which Wine runs a Windows program, in lowercase and without extension.
const WINE_LOADERS: &[&str] = &["wine", "wine64", "wine-preloader", "wine64-preloader"];

/// Whether `file_name`, with or without its extension and in any case, is the loader that Wine
/// (and so Proton) runs every Windows program under. Such a process says nothing about its program
/// through its executable, which is the same for all of them: the system names the process after
/// the Windows program, and the folder it runs in tells which game it belongs to.
#[must_use]
pub fn is_wine_loader(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    WINE_LOADERS.contains(&stem)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: the loader of Wine taken for an ordinary program, which merges every
    // Windows game of a machine into one program named after the loader; or a program whose
    // name merely begins with the same letters taken for the loader.
    #[test]
    fn only_the_loaders_of_wine_are_loaders() {
        for loader in ["wine64-preloader", "Wine-Preloader", "wine", "wine64.exe"] {
            assert!(is_wine_loader(loader), "{loader}");
        }
        for other in [
            "wineserver",
            "winetricks",
            "wine-helper",
            "twine",
            "game.exe",
        ] {
            assert!(!is_wine_loader(other), "{other}");
        }
    }
}
