//! Replacing an executable that may be running, and putting the previous one back.
//!
//! A running executable cannot be overwritten or deleted. On Linux and macOS another file can be
//! renamed over its name, and the running program keeps the file it started from. On Windows the
//! running file can only be renamed, so it is moved aside first.
//!
//! Every step is one rename or one hard link inside a single folder, which the system does
//! completely or not at all, and the new file is flushed to disk before it takes the name. So a
//! power cut leaves the old state or the new one, with one exception: on Windows the name is
//! empty between the two renames, and the previous file is then under its kept name. `status`
//! reports the missing program, and [`restore_executable`] or copying the executable again puts
//! a file back.
//!
//! The files a call needs besides the target (the new one, the kept one) must be in the target's
//! folder: that is what makes every step a rename and not a copy.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::os;
use crate::service::{Mechanism, ServiceError};

/// Ends the name of the file that holds a copy while a step is under way. A file with this name
/// left by a power cut is removed by the next call.
const STAGED: &str = ".swap";

const FLUSH: &str = "the new executable could not be flushed to disk; nothing was changed";
const KEEP: &str = "the previous executable could not be kept; nothing was changed";
const PUT: &str = "the executable could not be put in place; the previous one was left in place";

/// Puts `new` at the path of `target`, which may be running, and keeps the file that was there
/// under `keep_as`, replacing an older kept file. The running program keeps running its own
/// copy until it is restarted, for example with [`crate::restart_self`].
///
/// `new` and `keep_as` must be in the folder of `target`, so that each step is one atomic
/// rename, and `new` must be runnable. On Linux and macOS `target` is never missing, not even
/// for an instant. On Windows it is, between two renames; a power cut there leaves the previous
/// executable under the kept name, which [`restore_executable`] puts back, and a failure of the
/// second rename undoes the first.
///
/// # Errors
/// [`ServiceError::Invalid`] when a path is not usable, before anything is touched;
/// [`ServiceError::Executable`] when a step fails, with the files left as the message says.
pub fn replace_executable(target: &Path, new: &Path, keep_as: &Path) -> Result<(), ServiceError> {
    os::service::System::replace_executable(target, new, keep_as)
}

/// Puts the file kept under `kept` back at the path of `target`, which may be running, and keeps
/// the file it replaces under the kept name. Nothing is lost, and calling it again undoes it. A
/// missing `target`, as a power cut during a replacement on Windows leaves it, is filled.
///
/// # Errors
/// [`ServiceError::Invalid`] when a path is not usable or there is no kept file, before anything
/// is touched; [`ServiceError::Executable`] when a step fails, with the files left as the
/// message says.
pub fn restore_executable(target: &Path, kept: &Path) -> Result<(), ServiceError> {
    os::service::System::restore_executable(target, kept)
}

fn failed(action: &'static str) -> impl Fn(io::Error) -> ServiceError {
    move |source| ServiceError::Executable { action, source }
}

fn invalid(field: &'static str, reason: &'static str) -> ServiceError {
    ServiceError::Invalid { field, reason }
}

/// `path` with `suffix` added to its file name, in the same folder.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

fn check_target(target: &Path) -> Result<(), ServiceError> {
    if target.is_absolute() && target.file_name().is_some() {
        Ok(())
    } else {
        Err(invalid("target", "the path is not absolute"))
    }
}

/// `path` is a usable second file of an operation on `target`.
fn check_beside(target: &Path, field: &'static str, path: &Path) -> Result<(), ServiceError> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(invalid(field, "the path is not absolute"));
    }
    if path == target {
        return Err(invalid(field, "it is the executable itself"));
    }
    if path.parent() != target.parent() {
        return Err(invalid(
            field,
            "it must be in the folder of the executable, so that each step is one atomic rename",
        ));
    }
    Ok(())
}

/// The replacement exists and can be run.
fn check_runnable(path: &Path) -> Result<(), ServiceError> {
    let metadata =
        fs::metadata(path).map_err(|_| invalid("replacement", "the file does not exist"))?;
    if !metadata.is_file() {
        return Err(invalid("replacement", "it is not a file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(invalid(
                "replacement",
                "the file is not executable; set its execute permission first",
            ));
        }
    }
    Ok(())
}

fn check_replace(target: &Path, new: &Path, keep_as: &Path) -> Result<(), ServiceError> {
    check_target(target)?;
    check_beside(target, "replacement", new)?;
    check_beside(target, "kept", keep_as)?;
    if new == keep_as {
        return Err(invalid("kept", "it is the replacement itself"));
    }
    if !target.is_file() {
        return Err(invalid("target", "there is no executable to replace"));
    }
    check_runnable(new)
}

fn check_restore(target: &Path, kept: &Path) -> Result<(), ServiceError> {
    check_target(target)?;
    check_beside(target, "kept", kept)?;
    if kept.is_file() {
        Ok(())
    } else {
        Err(invalid(
            "kept",
            "there is no previous executable to restore",
        ))
    }
}

/// Writes the contents of `path` to disk, so that a rename of it never exposes a file whose
/// data was lost in a power cut.
fn flush_file(path: &Path) -> io::Result<()> {
    // Windows flushes through a handle that can write; elsewhere reading is enough.
    fs::OpenOptions::new()
        .read(true)
        .write(cfg!(windows))
        .open(path)?
        .sync_all()
}

/// Writes the folder of `path` to disk, so that a rename is not undone by a power cut after the
/// next step started. Best effort: a folder that cannot be flushed leaves the renames to the
/// file system's own journal, which keeps their order.
#[cfg(unix)]
fn flush_folder(path: &Path) {
    if let Some(folder) = path.parent()
        && let Ok(folder) = fs::File::open(folder)
    {
        let _ = folder.sync_all();
    }
}

/// Windows has no way to flush a folder; its journal keeps renames in order.
#[cfg(not(unix))]
fn flush_folder(_path: &Path) {}

/// Removes a file that may not be there.
fn remove_if_exists(path: &Path) -> Result<(), ServiceError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(failed(KEEP)(source)),
    }
}

/// Linux and macOS: the name of the executable never stops existing.
///
/// The file gets its second name by a hard link, then the new file is renamed over the first
/// name in one step.
#[cfg(any(not(windows), test))]
pub(crate) mod by_link {
    use super::{
        FLUSH, KEEP, PUT, Path, STAGED, ServiceError, beside, check_replace, check_restore, failed,
        flush_file, flush_folder, fs, remove_if_exists,
    };

    pub(crate) fn replace(target: &Path, new: &Path, keep_as: &Path) -> Result<(), ServiceError> {
        check_replace(target, new, keep_as)?;
        flush_file(new).map_err(failed(FLUSH))?;
        keep(target, keep_as)?;
        fs::rename(new, target).map_err(failed(PUT))?;
        flush_folder(target);
        Ok(())
    }

    /// Gives the file at `target` a second name, `kept`, and leaves the first in place. An older
    /// file under `kept` is replaced in the same step.
    pub(super) fn keep(target: &Path, kept: &Path) -> Result<(), ServiceError> {
        let staged = beside(kept, STAGED);
        remove_if_exists(&staged)?;
        fs::hard_link(target, &staged).map_err(failed(KEEP))?;
        let moved = fs::rename(&staged, kept);
        // After a failure the staged name would only be litter; after a success it is gone,
        // unless both names were the same file, when the rename does nothing.
        let _ = fs::remove_file(&staged);
        moved.map_err(failed(KEEP))?;
        flush_folder(kept);
        Ok(())
    }

    pub(crate) fn restore(target: &Path, kept: &Path) -> Result<(), ServiceError> {
        check_restore(target, kept)?;
        let staged = beside(kept, STAGED);
        remove_if_exists(&staged)?;
        let replaced = target.is_file();
        if replaced {
            fs::hard_link(target, &staged).map_err(failed(KEEP))?;
        }
        if let Err(source) = fs::rename(kept, target) {
            let _ = fs::remove_file(&staged);
            return Err(failed(PUT)(source));
        }
        flush_folder(target);
        if replaced {
            // Best effort: the restore is complete, and a file left under the staged name is
            // removed by the next call.
            let _ = fs::rename(&staged, kept);
            let _ = fs::remove_file(&staged);
        }
        Ok(())
    }
}

/// Windows: a running executable can be renamed but not replaced, so it is moved aside and the
/// new file takes its name. Between the two renames the name is empty.
#[cfg(any(windows, test))]
pub(crate) mod by_renaming {
    const PUT_BACK: &str = "the executable could not be put back after a failed replacement; \
        the previous one is under the kept name, call restore_executable to put it back";

    use super::{
        FLUSH, KEEP, PUT, Path, STAGED, ServiceError, beside, check_replace, check_restore, failed,
        flush_file, flush_folder, fs, remove_if_exists,
    };

    pub(crate) fn replace(target: &Path, new: &Path, keep_as: &Path) -> Result<(), ServiceError> {
        check_replace(target, new, keep_as)?;
        flush_file(new).map_err(failed(FLUSH))?;
        // An older kept file is replaced in the same step; a failure leaves everything as it was.
        fs::rename(target, keep_as).map_err(failed(KEEP))?;
        put(new, target, keep_as)?;
        flush_folder(target);
        Ok(())
    }

    /// Renames `new` to `target`, whose file was moved to `back`. When that fails the file at
    /// `back` returns to `target`, so the state is the one before.
    pub(super) fn put(new: &Path, target: &Path, back: &Path) -> Result<(), ServiceError> {
        match fs::rename(new, target) {
            Ok(()) => Ok(()),
            Err(source) => match fs::rename(back, target) {
                Ok(()) => Err(failed(PUT)(source)),
                Err(_) => Err(failed(PUT_BACK)(source)),
            },
        }
    }

    pub(crate) fn restore(target: &Path, kept: &Path) -> Result<(), ServiceError> {
        check_restore(target, kept)?;
        if target.is_file() {
            let staged = beside(kept, STAGED);
            remove_if_exists(&staged)?;
            fs::rename(target, &staged).map_err(failed(KEEP))?;
            put(kept, target, &staged)?;
            // Best effort: the restore is complete, and a file left under the staged name is
            // removed by the next call.
            let _ = fs::rename(&staged, kept);
        } else {
            fs::rename(kept, target).map_err(failed(PUT))?;
        }
        flush_folder(target);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Replace = fn(&Path, &Path, &Path) -> Result<(), ServiceError>;
    type Restore = fn(&Path, &Path) -> Result<(), ServiceError>;

    /// Both ways, on every system: the files and the contract are the same.
    fn ways() -> [(&'static str, Replace, Restore); 2] {
        [
            ("link", by_link::replace, by_link::restore),
            ("rename", by_renaming::replace, by_renaming::restore),
        ]
    }

    fn make(path: &Path, text: &str) {
        fs::write(path, text).expect("a file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("executable");
        }
    }

    fn read(path: &Path) -> Option<String> {
        fs::read_to_string(path).ok()
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .expect("a folder")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// A folder with the target `app` ("v1"), a newer file `new` ("v2") and an older kept file
    /// `old` ("v0").
    fn folder() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().expect("a folder");
        let (app, new, old) = (
            dir.path().join("app"),
            dir.path().join("new"),
            dir.path().join("old"),
        );
        make(&app, "v1");
        make(&new, "v2");
        make(&old, "v0");
        (dir, app, new, old)
    }

    // Mistake caught: the previous executable is lost or an older kept file stays, the new file
    // does not take the name, or a staging file is left in the folder.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn replacing_keeps_the_previous_file_and_gives_the_new_one_the_name() {
        for (way, replace, _) in ways() {
            let (dir, app, new, old) = folder();
            replace(&app, &new, &old).expect(way);
            assert_eq!(read(&app).as_deref(), Some("v2"), "{way}");
            assert_eq!(read(&old).as_deref(), Some("v1"), "{way}");
            assert_eq!(names(dir.path()), ["app", "old"], "{way}");
        }
    }

    // Mistake caught: restoring loses the copy it replaces, or cannot be undone, or fails when a
    // power cut left the name empty, or trips over a staging file a power cut left behind.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn restoring_puts_the_kept_file_back_and_keeps_the_one_it_replaces() {
        for (way, replace, restore) in ways() {
            let (dir, app, new, old) = folder();
            replace(&app, &new, &old).expect(way);
            fs::write(dir.path().join("old.swap"), "left by a power cut").expect("litter");
            restore(&app, &old).expect(way);
            assert_eq!(read(&app).as_deref(), Some("v1"), "{way}");
            assert_eq!(read(&old).as_deref(), Some("v2"), "{way}");
            assert_eq!(names(dir.path()), ["app", "old"], "{way}");
            restore(&app, &old).expect(way);
            assert_eq!(read(&app).as_deref(), Some("v2"), "{way}");
            assert_eq!(read(&old).as_deref(), Some("v1"), "{way}");

            // The state a power cut leaves on Windows between the two renames.
            fs::remove_file(&app).expect("an empty name");
            restore(&app, &old).expect(way);
            assert_eq!(read(&app).as_deref(), Some("v1"), "{way}");
            assert_eq!(names(dir.path()), ["app"], "{way}");
        }
    }

    // Mistake caught: a refused replacement still touches the files, or a replacement that cannot
    // run takes the name of the one that can.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_refused_or_failed_replacement_leaves_every_file_as_it_was() {
        for (way, replace, restore) in ways() {
            let (dir, app, new, old) = folder();
            let elsewhere = tempfile::tempdir().expect("another folder");
            let outside = elsewhere.path().join("new");
            make(&outside, "v9");
            let missing = dir.path().join("missing");
            let directory = dir.path().join("directory");
            fs::create_dir(&directory).expect("a directory");
            let before = names(dir.path());

            for (what, result) in [
                ("no new file", replace(&app, &missing, &old)),
                ("new file in another folder", replace(&app, &outside, &old)),
                ("kept name is the target", replace(&app, &new, &app)),
                ("kept name is the new file", replace(&app, &new, &new)),
                ("relative target", replace(Path::new("app"), &new, &old)),
                ("nothing to replace", replace(&missing, &new, &old)),
                // The system itself refuses to put a file over a folder.
                ("kept name is a folder", replace(&app, &new, &directory)),
                ("nothing kept to restore", restore(&app, &missing)),
            ] {
                assert!(result.is_err(), "{way}: {what} must be refused");
            }
            assert_eq!(read(&app).as_deref(), Some("v1"), "{way}");
            assert_eq!(read(&new).as_deref(), Some("v2"), "{way}");
            assert_eq!(read(&old).as_deref(), Some("v0"), "{way}");
            assert_eq!(
                names(dir.path()),
                before,
                "{way}: no file was added or lost"
            );
        }
    }

    // Mistake caught: a replacement without the execute permission takes the name and the
    // service can never start again.
    #[cfg(unix)]
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_replacement_that_cannot_run_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        for (way, replace, _) in ways() {
            let (_dir, app, new, old) = folder();
            fs::set_permissions(&new, fs::Permissions::from_mode(0o644)).expect("not executable");
            assert!(matches!(
                replace(&app, &new, &old),
                Err(ServiceError::Invalid {
                    field: "replacement",
                    ..
                })
            ));
            assert_eq!(read(&app).as_deref(), Some("v1"), "{way}");
        }
    }

    // Mistake caught: the Linux and macOS way reorders into move-then-put, which leaves the
    // service without an executable if the power goes between the steps.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_link_way_never_leaves_the_name_empty() {
        let (_dir, app, _new, old) = folder();
        by_link::keep(&app, &old).expect("the first step");
        assert_eq!(read(&app).as_deref(), Some("v1"), "the name is still taken");
        assert_eq!(
            read(&old).as_deref(),
            Some("v1"),
            "and the previous file is kept"
        );
    }

    // Mistake caught: a failure of the second rename on Windows leaves the service without an
    // executable instead of undoing the first rename.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_rename_way_undoes_its_first_step_when_the_second_fails() {
        let (dir, app, _new, old) = folder();
        // The state after the first rename: the name is empty and the file is under `old`.
        fs::rename(&app, &old).expect("the first rename");
        let missing = dir.path().join("missing");
        let result = by_renaming::put(&missing, &app, &old);
        assert!(matches!(result, Err(ServiceError::Executable { .. })));
        assert_eq!(
            read(&app).as_deref(),
            Some("v1"),
            "the file is back at the name"
        );
    }
}
