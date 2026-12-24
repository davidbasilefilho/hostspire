//! What the names of executables say, for the cases the structure of the process tree cannot
//! reveal. Names are lowercase and without the extension.
//!
//! Structure comes first: processes of one executable or one install folder belong together
//! (see [`crate::collect::classify`]). These lists only name the programs that start other programs and are
//! not what the person is using, the build tools whose whole tree is one build, and the programs
//! that are not worth recording.

use std::path::Path;

/// The lowercase file name of `path` without its extension. Both `/` and `\` separate the parts,
/// whatever system this runs on, so that paths read from another system or from a fixture mean
/// the same everywhere.
pub(in crate::collect) fn stem(path: &Path) -> String {
    let text = path.to_string_lossy();
    let name = text.rsplit(['/', '\\']).next().unwrap_or("");
    let stem = match name.rfind('.') {
        Some(dot) if dot > 0 => &name[..dot],
        _ => name,
    };
    stem.to_lowercase()
}

/// The lowercase name of a process, without a `.exe` extension.
pub(in crate::collect) fn plain(name: &str) -> String {
    let lower = name.to_lowercase();
    lower
        .strip_suffix(".exe")
        .map_or(lower.clone(), str::to_owned)
}

/// Programs the person uses that also start other programs on their behalf. A child of one is its
/// own activity unless it is one of the host's own helpers (the same executable or the same
/// install folder, outside every game library): terminals, shells, editors and development
/// environments, process supervisors, container and virtual machine hosts and remote shells.
pub(in crate::collect) const HOSTS: &[&str] = &[
    // Terminals and multiplexers.
    "windowsterminal",
    "wt",
    "alacritty",
    "wezterm",
    "wezterm-gui",
    "kitty",
    "gnome-terminal",
    "gnome-terminal-server",
    "konsole",
    "xterm",
    "terminal",
    "iterm2",
    "tmux",
    "screen",
    "zellij",
    // Shells.
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "nu",
    "cmd",
    "powershell",
    "pwsh",
    // Editors and development environments.
    "code",
    "code-insiders",
    "codium",
    "cursor",
    "zed",
    "idea",
    "idea64",
    "pycharm",
    "pycharm64",
    "clion",
    "clion64",
    "rustrover",
    "rustrover64",
    "webstorm",
    "webstorm64",
    "goland",
    "goland64",
    "rider",
    "rider64",
    "devenv",
    "sublime_text",
    "vim",
    "nvim",
    "emacs",
    // Process supervisors and service managers for the person's own programs.
    "pitchfork",
    "pm2",
    "supervisord",
    "foreman",
    "overmind",
    // Container and virtual machine hosts, WSL and remote shells.
    "docker",
    "podman",
    "wsl",
    "wslhost",
    "wslservice",
    "ssh",
    "mosh-server",
    "code-server",
    // File managers.
    "dolphin",
    "nautilus",
    "thunar",
];

/// Game launchers: hosts of games, never recorded themselves.
const LAUNCHERS: &[&str] = &[
    "steam",
    "steamwebhelper",
    "epicgameslauncher",
    "battle.net",
    "origin",
    "eadesktop",
    "ealauncher",
    "upc",
    "ubisoftconnect",
    "galaxyclient",
    "gog galaxy",
    "rockstarlauncher",
    "lutris",
    "heroic",
    "bottles",
    "playnite.desktopapp",
    "playnite.fullscreenapp",
];

/// Parts of the system that start programs: the desktop, service managers and remote entry
/// points. Hosts, never recorded themselves.
const SYSTEM_HOSTS: &[&str] = &[
    "explorer",
    "finder",
    "conhost",
    "openconsole",
    "services",
    "init",
    "systemd",
    "launchd",
    "sshd",
    "dockerd",
    // What a session or a game is started through.
    "uwsm",
    "gamescope",
    "gamescope-wl",
];

/// Compilers, package managers and build drivers: the root of a build.
pub(in crate::collect) const BUILD_TOOLS: &[&str] = &[
    "cargo",
    "rustc",
    "rustdoc",
    "clippy-driver",
    "gcc",
    "g++",
    "cc",
    "c++",
    "clang",
    "clang++",
    "make",
    "gmake",
    "mingw32-make",
    "ninja",
    "cmake",
    "msbuild",
    "dotnet",
    "nuget",
    "gradle",
    "gradlew",
    "mvn",
    "mvnw",
    "ant",
    "bazel",
    "buck2",
    "meson",
    "go",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "deno",
    "tsc",
    "webpack",
    "vite",
    "esbuild",
    "pip",
    "uv",
    "poetry",
    "maturin",
    "swift",
    "swift-build",
    "xcodebuild",
    "zig",
    "nim",
    "javac",
    "kotlinc",
    "ghc",
    "stack",
    "cabal",
    "cl",
    "link",
];

/// Components of the system, drivers and background services that are never what the person is
/// running.
const SYSTEM: &[&str] = &[
    "system",
    "registry",
    "memory compression",
    "smss",
    "csrss",
    "wininit",
    "winlogon",
    "lsass",
    "lsaiso",
    "svchost",
    "dwm",
    "fontdrvhost",
    "sihost",
    "taskhostw",
    "runtimebroker",
    "searchhost",
    "searchindexer",
    "shellexperiencehost",
    "startmenuexperiencehost",
    "textinputhost",
    "ctfmon",
    "dllhost",
    "audiodg",
    "spoolsv",
    "wmiprvse",
    "msmpeng",
    "securityhealthservice",
    "systemsettings",
    "applicationframehost",
    "backgroundtaskhost",
    "widgets",
    "xorg",
    "xwayland",
    "gnome-shell",
    "mutter",
    "kwin_x11",
    "kwin_wayland",
    "plasmashell",
    // Compositors, bars, notifications, lock screens and wallpapers of the desktops made of parts.
    "hyprland",
    "hyprlock",
    "hypridle",
    "hyprpaper",
    "hyprsunset",
    "hyprpolkitagent",
    "sway",
    "swaybg",
    "swayidle",
    "swaylock",
    "swaync",
    "swayosd-server",
    "niri",
    "river",
    "labwc",
    "wayfire",
    "cosmic-comp",
    "cosmic-panel",
    "waybar",
    "quickshell",
    "mako",
    "dunst",
    "xdg-desktop-portal",
    "xdg-desktop-portal-gnome",
    "xdg-desktop-portal-gtk",
    "xdg-desktop-portal-hyprland",
    "xdg-desktop-portal-kde",
    "xdg-desktop-portal-wlr",
    "pipewire",
    "pipewire-pulse",
    "wireplumber",
    "pulseaudio",
    "dbus-daemon",
    "dbus-broker",
    "polkitd",
    "networkmanager",
    "udisksd",
    "journald",
    "systemd-journald",
    "systemd-logind",
    "systemd-udevd",
    "kthreadd",
    "kernel_task",
    "windowserver",
    "loginwindow",
    "coreaudiod",
    "mds",
    "mds_stores",
    "mdworker",
    "mdworker_shared",
    "distnoted",
    "cfprefsd",
    "hostspire",
    "hostspired",
    // What Wine runs beside every Windows program, which the person never started.
    "wineserver",
    "winedevice",
    "wineboot",
    "winemenubuilder",
    "plugplay",
    "rpcss",
];

/// Words that mark an updater, an overlay, a crash handler, a game launcher or a helper that only
/// reports. A name is one of them when one of its words, the parts between `_`, `-`, `.` and
/// spaces, is the same: `crashpad_handler` is, `OverlayRacing` is not.
const AUXILIARY_WORDS: &[&str] = &[
    "crashpad",
    "overlay",
    "launcher",
    "installer",
    "uninstall",
    "uninstaller",
    "telemetry",
    "bootstrapper",
    "update",
    "updater",
];

/// Endings of words that mark an updater, for the names that run the words together
/// (`GoogleUpdate`, `OneDriveStandaloneUpdater`).
const AUXILIARY_ENDINGS: &[&str] = &["update", "updater"];

/// Run-together words that nothing else is called, found in a name from which separators are
/// removed: `UnityCrashHandler64`, `CrashReportClient`, `gameoverlayui`, `EpicWebHelper`.
const AUXILIARY_FUSED: &[&str] = &[
    "crashhandler",
    "crashreport",
    "crashsender",
    "bugreport",
    "errorreport",
    "bugsplat",
    "updatecheck",
    "elevationservice",
    "notificationhost",
    "gameoverlay",
    "webhelper",
];

/// Whether `plain_name` is a helper of the kinds [`AUXILIARY_WORDS`] lists.
fn is_auxiliary(plain_name: &str) -> bool {
    let mut words = plain_name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty());
    if words.any(|word| {
        AUXILIARY_WORDS.contains(&word) || AUXILIARY_ENDINGS.iter().any(|end| word.ends_with(end))
    }) {
        return true;
    }
    let squashed: String = plain_name.chars().filter(|c| c.is_alphanumeric()).collect();
    AUXILIARY_FUSED.iter().any(|part| squashed.contains(part))
}

/// Folders that belong to the system and hold no program the person runs.
const SYSTEM_FOLDERS: &[&str] = &[
    "/windows/",
    "/system/library/",
    "/usr/libexec/",
    "/usr/sbin/",
    "/sbin/",
    "/usr/lib/systemd/",
    "/lib/systemd/",
];

/// Shared folders of executables; the folder says nothing about one program.
const SHARED_FOLDERS: &[&str] = &[
    "bin",
    "sbin",
    "system32",
    "syswow64",
    "windows",
    "usr",
    "local",
    "scripts",
    "libexec",
    "tmp",
    "temp",
    "downloads",
    "desktop",
    "documents",
    "applications",
];

/// A host: its children are their own programs unless they are the host's helpers.
pub(in crate::collect) fn is_host(plain_name: &str) -> bool {
    HOSTS.contains(&plain_name)
        || LAUNCHERS.contains(&plain_name)
        || SYSTEM_HOSTS.contains(&plain_name)
}

/// A compiler, package manager or build driver.
pub(in crate::collect) fn is_build_tool(plain_name: &str) -> bool {
    BUILD_TOOLS.contains(&plain_name)
}

/// A component of the system, a launcher, or a program that is not worth recording: updater,
/// overlay, crash handler. A rule can include any of them.
pub(in crate::collect) fn is_ignored_by_default(plain_name: &str, path: Option<&Path>) -> bool {
    if SYSTEM.contains(&plain_name)
        || LAUNCHERS.contains(&plain_name)
        || SYSTEM_HOSTS.contains(&plain_name)
        || is_auxiliary(plain_name)
    {
        return true;
    }
    path.is_some_and(|path| {
        let normal = crate::collect::games::normalise(&path.to_string_lossy());
        // A system folder is recognised by its place near the root, so that a project whose
        // path happens to contain `windows` is not a system component.
        let from_root = normal
            .find('/')
            .map_or(normal.as_str(), |first| &normal[first..]);
        SYSTEM_FOLDERS
            .iter()
            .any(|folder| from_root.starts_with(folder))
    })
}

/// The folder that holds the executable, when the folder is its own: not a folder shared by many
/// programs, such as `bin` or `System32`, and not the root of a drive.
pub(in crate::collect) fn install_folder(path: &Path) -> Option<String> {
    let normal = crate::collect::games::normalise(&path.to_string_lossy());
    let (folder, _file) = normal.rsplit_once('/')?;
    let name = folder.rsplit('/').next().unwrap_or("");
    let depth = folder.split('/').filter(|part| !part.is_empty()).count();
    (depth >= 2 && !name.is_empty() && !SHARED_FOLDERS.contains(&name)).then(|| folder.to_owned())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    // Mistake caught: a program hidden because its name merely contains a word that marks a
    // helper (a racing game called `OverlayRacing`, a tool called `launcherkit`), or a helper of
    // a real program recorded as software (a crash handler, an updater, an overlay), judged on
    // the names such helpers really have.
    #[test]
    fn helpers_are_found_by_their_words_and_programs_that_mention_one_are_not() {
        for helper in [
            "crashpad_handler",
            "unitycrashhandler64",
            "crashreportclient",
            "crash_report",
            "example_updater",
            "googleupdate",
            "microsoftedgeupdate",
            "update",
            "gameoverlayui",
            "gameoverlayui64",
            "epicwebhelper",
            "minecraft launcher",
            "vc_redist.x64-installer",
            "uninstall_tool",
            "bugsplatrc64",
        ] {
            assert!(is_ignored_by_default(helper, None), "{helper}");
        }
        for program in [
            "overlayracing",
            "launcherkit",
            "blender",
            "installerforge",
            "telemetrydashboard",
            "updatefinder",
            "reporter",
        ] {
            assert!(!is_ignored_by_default(program, None), "{program}");
        }
    }

    // Mistake caught: the folder of every program in `bin` makes unrelated programs one
    // activity, or a drive root counts as an install folder.
    #[test]
    fn a_shared_folder_is_not_an_install_folder() {
        assert_eq!(install_folder(&PathBuf::from("/usr/bin/bash")), None);
        assert_eq!(
            install_folder(&PathBuf::from(r"C:\Windows\System32\cmd.exe")),
            None
        );
        assert_eq!(install_folder(&PathBuf::from("/bin/sh")), None);
        assert_eq!(
            install_folder(&PathBuf::from(
                r"C:\Program Files\Example Browser\browser.exe"
            )),
            Some("c:/program files/example browser".to_owned())
        );
    }

    // Mistake caught: a system folder match on any path that merely contains `windows`, which
    // would hide a project, or a system component being recorded as software.
    #[test]
    fn system_components_are_ignored_and_projects_named_windows_are_not() {
        assert!(is_ignored_by_default("svchost", None));
        assert!(is_ignored_by_default(
            "tool",
            Some(&PathBuf::from(r"C:\Windows\System32\tool.exe"))
        ));
        assert!(!is_ignored_by_default(
            "tool",
            Some(&PathBuf::from("/home/someone/windows/tool"))
        ));
        assert!(is_ignored_by_default("example_updater", None));
        assert!(is_ignored_by_default("gameoverlayui", None));
        assert!(!is_ignored_by_default("blender", None));
    }
}
