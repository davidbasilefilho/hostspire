//! Hostspire never touches another program: it opens no process with more than the right to read
//! its image path, reads no memory, injects nothing and installs no hook. A game with anti-cheat
//! can take any of these for an attack. The checks read every Rust source of the repository, so
//! a change that adds one of them fails here, not on someone's machine.

use std::fs;
use std::path::{Path, PathBuf};

const THIS_FILE: &str = "never_touches_programs.rs";

/// The one file that lists processes with `sysinfo`, which is compiled only where `sysinfo` does
/// not open every process with the right to read its memory.
const SYSINFO_PROCESSES: &str = "sysinfo_processes.rs";

fn collect(folder: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if name != "target" && name != ".git" {
                collect(&path, found);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") && name != THIS_FILE {
            found.push(path);
        }
    }
}

/// Every Rust source of `crates` and `apps`, with its text.
fn repository() -> Vec<(PathBuf, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let mut files = Vec::new();
    for folder in ["crates", "apps"] {
        collect(&root.join(folder), &mut files);
    }
    files
        .into_iter()
        .filter_map(|path| fs::read_to_string(&path).ok().map(|text| (path, text)))
        .collect()
}

fn mentions<'a>(files: &'a [(PathBuf, String)], token: &str) -> Vec<&'a Path> {
    files
        .iter()
        .filter(|(_, text)| text.contains(token))
        .map(|(path, _)| path.as_path())
        .collect()
}

/// Guards against a wrong path that would make every check pass because nothing was read.
fn assert_read_the_repository(files: &[(PathBuf, String)]) {
    assert!(
        files.iter().any(|(path, _)| path.ends_with("src/lib.rs")
            && path.to_string_lossy().contains("hostspire-platform")),
        "the sources of hostspire-platform were not found"
    );
}

// Mistake caught: code that asks for memory access, injection or hooks, or for any access right
// beyond the limited query, which an anti-cheat treats as hostile.
#[test]
#[cfg_attr(miri, ignore)]
fn no_source_asks_for_memory_injection_hook_or_full_process_rights() {
    let files = repository();
    assert_read_the_repository(&files);
    let forbidden = [
        ["PROCESS_VM", "_READ"].concat(),
        ["PROCESS_VM", "_WRITE"].concat(),
        ["PROCESS_VM", "_OPERATION"].concat(),
        ["PROCESS_ALL", "_ACCESS"].concat(),
        ["PROCESS_QUERY", "_INFORMATION"].concat(),
        ["PROCESS_DUP", "_HANDLE"].concat(),
        ["PROCESS_CREATE", "_THREAD"].concat(),
        ["Read", "ProcessMemory"].concat(),
        ["Write", "ProcessMemory"].concat(),
        ["Nt", "ReadVirtualMemory"].concat(),
        ["SetWindows", "HookEx"].concat(),
        ["Create", "RemoteThread"].concat(),
    ];
    for token in &forbidden {
        let offenders = mentions(&files, token);
        assert!(offenders.is_empty(), "{token} appears in {offenders:?}");
    }
}

// Mistake caught: a process opened for anything but its image path, for example by a new call
// that copies the broad rights `sysinfo` asks for.
#[test]
#[cfg_attr(miri, ignore)]
fn a_process_is_opened_only_with_the_limited_query_right() {
    let files = repository();
    assert_read_the_repository(&files);
    let call = "OpenProcess(";
    let limited = ["PROCESS_QUERY_", "LIMITED_INFORMATION"].concat();
    let mut seen = 0;
    for (path, text) in &files {
        for (start, _) in text.match_indices(call) {
            seen += 1;
            let after = &text[start + call.len()..];
            let end = after
                .char_indices()
                .nth(120)
                .map_or(after.len(), |(index, _)| index);
            assert!(
                after[..end].contains(&limited),
                "{} opens a process without the limited query right",
                path.display()
            );
        }
    }
    assert!(seen > 0, "the one place that opens a process was not found");
}

// Mistake caught: the process list of `sysinfo`, which opens every process with the right to
// read its memory, compiled for Windows.
#[test]
#[cfg_attr(miri, ignore)]
fn the_process_list_of_sysinfo_is_never_compiled_for_windows() {
    let files = repository();
    assert_read_the_repository(&files);
    let tokens = [
        "refresh_processes",
        "refresh_process(",
        "ProcessesToUpdate",
        "ProcessRefreshKind",
        "refresh_all(",
        "new_all(",
        ".processes()",
        "RefreshKind::everything",
    ];
    for token in tokens {
        let offenders: Vec<&Path> = mentions(&files, token)
            .into_iter()
            .filter(|path| !path.ends_with(SYSINFO_PROCESSES))
            .collect();
        assert!(offenders.is_empty(), "{token} appears in {offenders:?}");
    }

    // The one file that may use them is declared only for systems other than Windows.
    let (_, lib) = files
        .iter()
        .find(|(path, _)| {
            path.ends_with("src/lib.rs") && path.to_string_lossy().contains("hostspire-platform")
        })
        .expect("the library root");
    let lines: Vec<&str> = lib.lines().map(str::trim).collect();
    let position = lines
        .iter()
        .position(|line| *line == "mod sysinfo_processes;")
        .expect("the module is declared");
    assert_eq!(
        lines[position - 1],
        "#[cfg(not(windows))]",
        "the sysinfo process list must be declared for systems other than Windows only"
    );
    assert!(
        mentions(&files, "ProcessesToUpdate")
            .iter()
            .any(|path| path.ends_with(SYSINFO_PROCESSES)),
        "the scan no longer sees the file it exempts"
    );
}
