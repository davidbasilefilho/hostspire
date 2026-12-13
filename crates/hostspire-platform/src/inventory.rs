//! What the machine is: operating system, CPU, board, memory, GPUs, disks, displays, security
//! state, developer toolchains and installed software.
//!
//! Serial numbers, user names and network addresses are never read. Each part is collected on its
//! own: a part that cannot be read stays empty and is explained in
//! [`InventoryReport::diagnostics`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sysinfo::{CpuRefreshKind, Gpus, Motherboard, System};

use crate::command;
use crate::os;
use crate::types::Diagnostic;

/// The operating system.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OsInfo {
    /// Edition, such as `Windows 11 Pro` or `Ubuntu 24.04`.
    pub name: String,
    /// Release, such as `25H2`.
    pub version: Option<String>,
    /// Build, such as `26300.1234`.
    pub build: Option<String>,
    /// Kernel release.
    pub kernel: Option<String>,
    /// CPU architecture, such as `x86_64`.
    pub arch: String,
}

/// The processor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuInfo {
    /// Marketing name.
    pub model: String,
    /// Physical cores.
    pub physical_cores: Option<u32>,
    /// Logical cores.
    pub logical_cores: Option<u32>,
}

/// The motherboard and its firmware.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardInfo {
    /// Manufacturer.
    pub vendor: Option<String>,
    /// Model.
    pub model: Option<String>,
    /// BIOS or UEFI version.
    pub bios_version: Option<String>,
    /// BIOS or UEFI release date as the firmware writes it.
    pub bios_date: Option<String>,
}

/// One installed memory module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryModuleInfo {
    /// Slot name printed on the board.
    pub slot: Option<String>,
    /// Capacity in bytes.
    pub size_bytes: Option<u64>,
    /// Manufacturer's part number.
    pub part_number: Option<String>,
    /// Rated speed in mega-transfers per second.
    pub rated_mts: Option<u32>,
    /// Speed it runs at in mega-transfers per second.
    pub configured_mts: Option<u32>,
}

/// A graphics adapter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GpuInfo {
    /// Marketing name.
    pub name: String,
    /// Dedicated video memory in bytes.
    pub vram_bytes: Option<u64>,
    /// Installed driver version.
    pub driver_version: Option<String>,
}

/// A physical disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiskInfo {
    /// Model name.
    pub model: Option<String>,
    /// `HDD`, `SSD` or `NVMe`.
    pub kind: Option<String>,
    /// Capacity in bytes.
    pub size_bytes: Option<u64>,
}

/// A display and its current mode.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DisplayInfo {
    /// Driver-given monitor name.
    pub name: Option<String>,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Refresh rate in hertz.
    pub refresh_hz: Option<f64>,
}

/// Security features that can be read without elevation; `None` when they cannot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecurityInfo {
    /// Whether Secure Boot is on.
    pub secure_boot: Option<bool>,
    /// Whether memory integrity (hypervisor-enforced code integrity) is on.
    pub memory_integrity: Option<bool>,
}

/// A developer tool found on the search path.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct ToolchainInfo {
    /// Tool name, such as `rustc`.
    pub name: String,
    /// Version it reports.
    pub version: String,
}

/// An installed program.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct SoftwareInfo {
    /// Display name.
    pub name: String,
    /// Version, when listed.
    pub version: Option<String>,
}

/// Everything the machine is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Inventory {
    /// The operating system.
    pub os: OsInfo,
    /// The processor.
    pub cpu: CpuInfo,
    /// The motherboard and its firmware.
    pub board: BoardInfo,
    /// Installed memory modules.
    pub memory: Vec<MemoryModuleInfo>,
    /// Installed memory in total.
    pub memory_total_bytes: Option<u64>,
    /// Graphics adapters.
    pub gpus: Vec<GpuInfo>,
    /// Physical disks.
    pub disks: Vec<DiskInfo>,
    /// Attached displays.
    pub displays: Vec<DisplayInfo>,
    /// Security features.
    pub security: SecurityInfo,
    /// Developer tools found on the search path.
    pub toolchains: Vec<ToolchainInfo>,
    /// Installed programs.
    pub software: Vec<SoftwareInfo>,
}

/// A list of the inventory, for saying which ones could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InventoryPart {
    /// [`Inventory::memory`].
    Memory,
    /// [`Inventory::gpus`].
    Gpus,
    /// [`Inventory::disks`].
    Disks,
    /// [`Inventory::displays`].
    Displays,
    /// [`Inventory::software`].
    Software,
    /// [`Inventory::toolchains`].
    Toolchains,
}

/// An inventory and the reasons parts of it are missing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InventoryReport {
    /// What could be read.
    pub inventory: Inventory,
    /// Why the rest could not.
    pub diagnostics: Vec<Diagnostic>,
    /// The lists that could not be read, so that they are empty without the machine having none:
    /// a list that is empty and not in here is empty because there is nothing in it. A caller that
    /// compares two inventories leaves these lists out of the comparison.
    pub unreadable: Vec<InventoryPart>,
}

impl InventoryReport {
    pub(crate) fn note(&mut self, source: &'static str, reason: impl Into<String>) {
        self.diagnostics.push(Diagnostic {
            source,
            reason: reason.into(),
        });
    }

    /// Notes why `part` could not be read, and that its list is empty for that reason.
    pub(crate) fn note_unreadable(
        &mut self,
        part: InventoryPart,
        source: &'static str,
        reason: impl Into<String>,
    ) {
        self.note(source, reason);
        self.mark_unreadable(part);
    }

    /// Says that `part` could not be read, when a diagnostic has been given already.
    pub(crate) fn mark_unreadable(&mut self, part: InventoryPart) {
        if !self.unreadable.contains(&part) {
            self.unreadable.push(part);
        }
    }
}

/// Reads the whole inventory. It runs commands and walks the registry or package database, so
/// it takes seconds: call it rarely and off any thread that must stay responsive.
#[must_use]
pub fn collect_inventory() -> InventoryReport {
    let mut report = InventoryReport::default();
    common(&mut report);
    os::inventory(&mut report);
    report.inventory.toolchains = toolchains(&mut report);
    report
}

fn nonempty(text: impl AsRef<str>) -> Option<String> {
    let text = text.as_ref().trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// The parts every system answers the same way, through the system information library.
fn common(report: &mut InventoryReport) {
    let inventory = &mut report.inventory;
    inventory.os = OsInfo {
        name: System::long_os_version()
            .or_else(|_| System::name())
            .unwrap_or_default(),
        version: System::os_version().ok().and_then(nonempty),
        build: None,
        kernel: System::kernel_version().ok().and_then(nonempty),
        arch: System::cpu_arch(),
    };
    if inventory.os.name.is_empty() {
        report.note("os", "the system does not report its name");
    }
    let inventory = &mut report.inventory;
    match System::new() {
        Ok(mut system) => {
            system.refresh_cpu_specifics(CpuRefreshKind::nothing());
            system.refresh_memory_specifics(sysinfo::MemoryRefreshKind::nothing().with_ram());
            inventory.cpu = CpuInfo {
                model: system
                    .cpus()
                    .first()
                    .map(|cpu| cpu.brand().trim().to_owned())
                    .unwrap_or_default(),
                physical_cores: System::physical_core_count()
                    .ok()
                    .and_then(|count| u32::try_from(count).ok()),
                logical_cores: u32::try_from(system.cpus().len())
                    .ok()
                    .filter(|count| *count > 0),
            };
            inventory.memory_total_bytes = Some(system.total_memory()).filter(|bytes| *bytes > 0);
        }
        Err(error) => report.note("cpu", format!("the system could not be queried: {error}")),
    }
    match Motherboard::new() {
        Ok(board) => {
            report.inventory.board.vendor = board.vendor_name().and_then(nonempty);
            report.inventory.board.model = board.name().and_then(nonempty);
        }
        Err(error) => report.note(
            "board",
            format!("the motherboard could not be queried: {error}"),
        ),
    }
    match Gpus::new_with_refreshed_list() {
        Ok(gpus) => {
            let mut listed: Vec<_> = gpus.into_iter().collect();
            listed.sort_by(|a, b| a.pci().cmp(b.pci()));
            report.inventory.gpus = listed
                .into_iter()
                .filter_map(|gpu| {
                    Some(GpuInfo {
                        name: gpu.model().and_then(nonempty)?,
                        vram_bytes: gpu.total_memory().filter(|bytes| *bytes > 0),
                        driver_version: None,
                    })
                })
                .collect();
        }
        Err(error) => report.note_unreadable(
            InventoryPart::Gpus,
            "gpu",
            format!("the GPUs could not be listed: {error}"),
        ),
    }
}

/// Tools worth knowing the version of when comparing performance across machines or builds.
const TOOLCHAINS: &[(&str, &[&str])] = &[
    ("rustc", &["--version"]),
    ("cargo", &["--version"]),
    ("node", &["--version"]),
    ("bun", &["--version"]),
    ("deno", &["--version"]),
    ("npm", &["--version"]),
    ("python", &["--version"]),
    ("python3", &["--version"]),
    ("go", &["version"]),
    ("java", &["--version"]),
    ("dotnet", &["--version"]),
    ("gcc", &["--version"]),
    ("clang", &["--version"]),
    ("cmake", &["--version"]),
    ("ninja", &["--version"]),
    ("git", &["--version"]),
    ("zig", &["version"]),
];

/// How long a tool may take to print its version.
const TOOL_TIMEOUT: Duration = Duration::from_secs(5);

/// Finds each tool on the search path and asks it for its version. The directory the program
/// runs in is not searched, and a tool is run only by its full path.
fn toolchains(report: &mut InventoryReport) -> Vec<ToolchainInfo> {
    let Some(path) = std::env::var_os("PATH") else {
        report.note_unreadable(
            InventoryPart::Toolchains,
            "toolchains",
            "the search path is not set",
        );
        return Vec::new();
    };
    let directories: Vec<PathBuf> = std::env::split_paths(&path)
        .filter(|directory| directory.is_absolute() && !is_store_alias_directory(directory))
        .collect();
    let directories = without_shims(directories, Path::new("/"), cfg!(target_os = "macos"));
    let mut found = Vec::new();
    for (name, arguments) in TOOLCHAINS {
        let Some(executable) = find_executable(&directories, name) else {
            continue;
        };
        match run_for_version(&executable, arguments) {
            Ok(Some(version)) => found.push(ToolchainInfo {
                name: (*name).to_owned(),
                version,
            }),
            Ok(None) => {}
            // A tool that is there and does not say its version is a finding, not an absence.
            Err(reason) => report.note("toolchains", format!("{name}: {reason}")),
        }
    }
    found.sort();
    found
}

/// Without the developer tools, the programs of macOS's `/usr/bin` that belong to them (`git`,
/// `clang`, `python3`, `java` and others) are stubs, and running one opens a window that offers
/// to install them. So the folder is left out of the search until they are installed, under
/// `root`, the root of the file system.
fn without_shims(directories: Vec<PathBuf>, root: &Path, on_macos: bool) -> Vec<PathBuf> {
    let installed = root
        .join("Library/Developer/CommandLineTools/usr/bin")
        .is_dir()
        || root
            .join("Applications/Xcode.app/Contents/Developer")
            .is_dir();
    if !on_macos || installed {
        return directories;
    }
    let shims = root.join("usr/bin");
    directories
        .into_iter()
        .filter(|directory| *directory != shims)
        .collect()
}

/// Windows puts placeholder launchers for store apps in this directory; running one can open
/// the store.
fn is_store_alias_directory(directory: &Path) -> bool {
    directory
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case("WindowsApps"))
}

fn find_executable(directories: &[PathBuf], name: &str) -> Option<PathBuf> {
    let extensions: Vec<OsString> = if cfg!(windows) {
        vec!["exe".into(), "cmd".into(), "bat".into()]
    } else {
        vec![OsString::new()]
    };
    for directory in directories {
        for extension in &extensions {
            let mut candidate = directory.join(name);
            if !extension.is_empty() {
                candidate.set_extension(extension);
            }
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// The version a tool prints, `Ok(None)` when what it prints holds none, and the reason when it
/// could not be started, did not answer in time or exited with an error: what it printed then is
/// not a version.
fn run_for_version(executable: &Path, arguments: &[&str]) -> Result<Option<String>, String> {
    let output = command::run(executable, arguments, TOOL_TIMEOUT)?;
    if !output.success {
        return Err("it exited with an error".to_owned());
    }
    let first_line = |text: &str| {
        text.lines()
            .find(|line| !line.trim().is_empty())
            .map(str::to_owned)
    };
    Ok(first_line(&output.stdout)
        .or_else(|| first_line(&output.stderr))
        .and_then(|line| parse_version(&line)))
}

/// The first dotted number in a line, such as `1.100.1` in `rustc 1.100.1 (20ddd0171 2026-11-25)`.
/// A one or two letter prefix, as in `v26.15.0` or `go1.22.3`, is dropped.
pub(crate) fn parse_version(line: &str) -> Option<String> {
    line.split_whitespace().find_map(|word| {
        let digits_from = word.find(|c: char| c.is_ascii_digit())?;
        let prefix = &word[..digits_from];
        if prefix.len() > 2 || !prefix.chars().all(|c| c.is_ascii_alphabetic()) {
            return None;
        }
        let bytes = &word.as_bytes()[digits_from..];
        let mut end = 0;
        let mut dots = 0;
        while end < bytes.len()
            && (bytes[end].is_ascii_digit()
                || (bytes[end] == b'.' && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)))
        {
            dots += usize::from(bytes[end] == b'.');
            end += 1;
        }
        (dots >= 1).then(|| word[digits_from..digits_from + end].to_owned())
    })
}

/// Programs that are not software the person installed.
pub(crate) fn is_noise(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("update for")
        || lower.starts_with("security update")
        || lower.starts_with("hotfix")
        || (lower.starts_with("kb")
            && lower[2..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit()))
}

/// Sorts and removes duplicates, so that an unchanged machine produces an equal list.
pub(crate) fn tidy_software(mut software: Vec<SoftwareInfo>) -> Vec<SoftwareInfo> {
    software.retain(|entry| !entry.name.is_empty() && !is_noise(&entry.name));
    software.sort();
    software.dedup();
    software
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_found_in_the_first_lines_tools_print() {
        for (line, version) in [
            ("rustc 1.100.1 (20ddd0171 2026-11-25)", "1.100.1"),
            ("v22.11.0", "22.11.0"),
            ("go version go1.22.3 linux/amd64", "1.22.3"),
            ("git version 2.56.1.windows.1", "2.56.1"),
            ("Python 3.15.3", "3.15.3"),
        ] {
            assert_eq!(parse_version(line).as_deref(), Some(version), "{line}");
        }
        assert_eq!(parse_version("no digits here"), None);
    }

    // Mistake caught: the error text of a tool that failed read as its version, or a tool that
    // failed left out as if it were not installed.
    #[test]
    #[cfg(unix)]
    #[cfg_attr(miri, ignore)]
    fn a_tool_that_exits_with_an_error_has_no_version_and_gives_its_reason() {
        let says = run_for_version(Path::new("/bin/echo"), &["tool 1.2.3"]);
        assert_eq!(says, Ok(Some("1.2.3".to_owned())));
        let fails = run_for_version(Path::new("/bin/false"), &[]);
        assert!(fails.is_err());
    }

    // Mistake caught: the stubs of macOS's `/usr/bin` run without the developer tools, which opens
    // a window offering to install them each time the inventory is read.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_stubs_of_a_machine_without_developer_tools_are_not_run() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        let search = vec![root.join("usr/bin"), root.join("opt/homebrew/bin")];
        assert_eq!(
            without_shims(search.clone(), root, true),
            vec![root.join("opt/homebrew/bin")]
        );
        assert_eq!(without_shims(search.clone(), root, false), search);

        std::fs::create_dir_all(root.join("Library/Developer/CommandLineTools/usr/bin"))
            .expect("create");
        assert_eq!(without_shims(search.clone(), root, true), search);
    }

    #[test]
    fn software_lists_are_sorted_deduplicated_and_without_updates() {
        let entry = |name: &str| SoftwareInfo {
            name: name.to_owned(),
            version: None,
        };
        let tidy = tidy_software(vec![
            entry("Steam"),
            entry("Security Update for Windows"),
            entry("KB5001234"),
            entry("Steam"),
            entry("Blender"),
            entry(""),
        ]);
        assert_eq!(tidy, vec![entry("Blender"), entry("Steam")]);
    }
}
