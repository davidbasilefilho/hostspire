//! Updates: noticing a newer installed command, swapping it in, going back when it does not start,
//! keeping the last copy that worked and installing a release only when every rule allows it.
//!
//! The copies here are small text files whose last word is their version, and a fake probe reads
//! it, so that nothing is run and every system takes the same path.

use std::fs;
use std::path::{Path, PathBuf};

use hostspire::daemon::update::{
    Placed, Probe, Start, UpdateError, Updater, attention, place_copy, write_installed_command,
};
use hostspire::paths::{Paths, create_private_dir};
use semver::Version;
use time::OffsetDateTime;

/// Reads the version from the last word of the file.
struct TextVersion;

impl Probe for TextVersion {
    fn version_of(&self, executable: &Path) -> Result<Version, UpdateError> {
        let text = fs::read_to_string(executable).unwrap();
        let word = text.split_whitespace().last().unwrap();
        Ok(Version::parse(word).unwrap())
    }
}

/// A data folder with the registered copy at version 1.0.0, which has worked, and an installed
/// command beside it. The folder is also the home folder of the user.
struct Machine {
    root: tempfile::TempDir,
    paths: Paths,
    installed: PathBuf,
}

/// Makes a file that a process could run: on Unix a swap refuses a copy without an execute bit.
fn write_program(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

impl Machine {
    fn new() -> Machine {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        create_private_dir(&paths.bin_dir()).unwrap();
        write_program(&paths.service_executable(), "hostspired 1.0.0");
        let installed = root.path().join("installed-hostspired");
        write_program(&installed, "hostspired 1.0.0");
        write_installed_command(&paths, &installed).unwrap();
        let machine = Machine {
            root,
            paths,
            installed,
        };
        // The copy that is registered has run before, which is what makes it the one to keep.
        machine.updater("1.0.0").confirm().unwrap();
        machine
    }

    /// What a package manager does: puts another file in place of the installed command.
    fn install(&self, text: &str) {
        write_program(&self.installed, text);
    }

    fn registered(&self) -> String {
        fs::read_to_string(self.paths.service_executable()).unwrap()
    }

    fn previous(&self) -> String {
        fs::read_to_string(self.paths.previous_executable()).unwrap()
    }

    fn updater(&self, running: &str) -> Updater {
        Updater::new(&self.paths, running)
            .unwrap()
            .with_home(self.root.path())
    }

    /// Installs 2.0.0, swaps it in and starts it three times without it ever reaching `running`.
    /// Returns what the third start said.
    fn fail_version_two(&self) -> Start {
        self.install("hostspired 2.0.0");
        let old = self.updater("1.0.0");
        assert!(old.check_installed(&TextVersion).unwrap().is_some());
        assert_eq!(self.registered(), "hostspired 2.0.0");
        let new = self.updater("2.0.0");
        assert_eq!(new.starting().unwrap(), Start::Trial { attempt: 1 });
        assert_eq!(new.starting().unwrap(), Start::Trial { attempt: 2 });
        new.starting().unwrap()
    }
}

// Mistake caught: a new copy that cannot run staying in place, so that the service never starts
// again, instead of the previous copy coming back after two starts that did not reach running.
#[test]
#[cfg_attr(miri, ignore)]
fn a_new_copy_that_never_reaches_running_is_replaced_by_the_previous_one() {
    let machine = Machine::new();

    let third = machine.fail_version_two();

    assert_eq!(
        third,
        Start::RolledBack {
            failed: "2.0.0".to_owned(),
            restored: "1.0.0".to_owned(),
        }
    );
    assert_eq!(machine.registered(), "hostspired 1.0.0");
}

// Mistake caught: a new copy that meets a failure that another start cannot cure, such as storage
// it cannot use, being started again and again until the count runs out, and a copy that is not on
// trial being replaced by an older one because it met the same failure.
#[test]
#[cfg_attr(miri, ignore)]
fn a_copy_on_trial_that_cannot_work_here_goes_back_at_once_and_one_that_is_not_never_does() {
    let machine = Machine::new();
    assert_eq!(
        machine.updater("1.0.0").roll_back().unwrap(),
        Start::Normal,
        "the copy that worked is not on trial"
    );
    assert_eq!(machine.registered(), "hostspired 1.0.0");

    machine.install("hostspired 2.0.0");
    assert!(
        machine
            .updater("1.0.0")
            .check_installed(&TextVersion)
            .unwrap()
            .is_some()
    );
    let new = machine.updater("2.0.0");
    assert_eq!(new.starting().unwrap(), Start::Trial { attempt: 1 });

    assert_eq!(
        new.roll_back().unwrap(),
        Start::RolledBack {
            failed: "2.0.0".to_owned(),
            restored: "1.0.0".to_owned(),
        }
    );
    assert_eq!(machine.registered(), "hostspired 1.0.0");
}

// Mistake caught: a disk that stays full for a few minutes using up the trial of a good version,
// because the system starts the service again and again, so that the version is skipped for ever.
#[test]
#[cfg_attr(miri, ignore)]
fn starts_that_ended_for_the_machine_do_not_use_up_the_trial() {
    let machine = Machine::new();
    machine.install("hostspired 2.0.0");
    let old = machine.updater("1.0.0");
    assert!(old.check_installed(&TextVersion).unwrap().is_some());
    let new = machine.updater("2.0.0");

    for _ in 0..5 {
        assert_eq!(new.starting().unwrap(), Start::Trial { attempt: 1 });
        new.uncount().unwrap();
    }

    assert_eq!(machine.registered(), "hostspired 2.0.0");
}

// Mistake caught: a new copy that did reach running being rolled back anyway, because the trial
// was never closed, which would undo every update on its third start.
#[test]
#[cfg_attr(miri, ignore)]
fn a_new_copy_that_reaches_running_stays() {
    let machine = Machine::new();
    machine.install("hostspired 2.0.0");
    assert!(
        machine
            .updater("1.0.0")
            .check_installed(&TextVersion)
            .unwrap()
            .is_some()
    );

    let new = machine.updater("2.0.0");
    assert_eq!(new.starting().unwrap(), Start::Trial { attempt: 1 });
    assert!(new.confirm().unwrap());

    for _ in 0..4 {
        assert_eq!(new.starting().unwrap(), Start::Normal);
    }
    assert_eq!(machine.registered(), "hostspired 2.0.0");
}

// Mistake caught: a version that failed to start being swapped in again at once, an endless loop
// of updates and rollbacks, or every later version being skipped along with it.
#[test]
#[cfg_attr(miri, ignore)]
fn a_version_that_failed_is_not_tried_again_but_a_later_one_is() {
    let machine = Machine::new();
    assert!(matches!(
        machine.fail_version_two(),
        Start::RolledBack { .. }
    ));
    let old = machine.updater("1.0.0");

    // The installed command changes again, with the same version.
    machine.install("hostspired release 2.0.0");
    assert!(old.check_installed(&TextVersion).unwrap().is_none());
    assert_eq!(machine.registered(), "hostspired 1.0.0");

    machine.install("hostspired 2.0.1");
    let swapped = old
        .check_installed(&TextVersion)
        .unwrap()
        .expect("a later version is taken");
    assert_eq!(swapped.to, "2.0.1");
}

// Mistake caught: a return to the previous copy that the history never hears of, because the
// process that made it ended before it recorded it, or one that is recorded again at every start.
#[test]
#[cfg_attr(miri, ignore)]
fn a_return_to_the_previous_copy_is_reported_until_it_is_recorded() {
    let machine = Machine::new();
    assert_eq!(machine.updater("1.0.0").unreported_return(), None);
    assert!(matches!(
        machine.fail_version_two(),
        Start::RolledBack { .. }
    ));

    let restored = machine.updater("1.0.0");
    let expected = Some(("2.0.0".to_owned(), "1.0.0".to_owned()));
    assert_eq!(restored.unreported_return(), expected);
    assert_eq!(
        restored.unreported_return(),
        expected,
        "reading it does not use it up"
    );

    restored.return_reported().unwrap();

    assert_eq!(machine.updater("1.0.0").unreported_return(), None);
}

// Mistake caught: a copy that is older than, or the same as, the running one being swapped in,
// which would put an old version back every time a package manager touches the command.
#[test]
#[cfg_attr(miri, ignore)]
fn an_installed_command_that_is_not_newer_is_left_alone() {
    let machine = Machine::new();
    machine.install("hostspired 0.9.0");

    let swapped = machine
        .updater("1.0.0")
        .check_installed(&TextVersion)
        .unwrap();

    assert!(swapped.is_none());
    assert_eq!(machine.registered(), "hostspired 1.0.0");
}

// Mistake caught: the previous copy being replaced by one that never ran, so that a failed update
// has nothing to go back to: installing again while the new copy is on trial, the running
// service swapping to a version that is in place already instead of restarting onto it, and a copy
// that is not confirmed being replaced by a third.
#[test]
#[cfg_attr(miri, ignore)]
fn the_previous_copy_is_always_the_last_one_that_worked() {
    let machine = Machine::new();
    let newer = machine.root.path().join("newer-hostspired");

    // `service install` puts version 2.0.0 over the running one.
    write_program(&newer, "hostspired 2.0.0");
    assert_eq!(
        place_copy(&machine.paths, &newer, "2.0.0").unwrap(),
        Placed::Replaced
    );
    assert_eq!(machine.registered(), "hostspired 2.0.0");
    assert_eq!(machine.previous(), "hostspired 1.0.0");

    // The running service only restarts onto the copy that is in place.
    let swapped = machine
        .updater("1.0.0")
        .check_installed(&TextVersion)
        .unwrap()
        .expect("the copy in place is the next to run");
    assert_eq!(swapped.to, "2.0.0");
    assert_eq!(machine.registered(), "hostspired 2.0.0");
    assert_eq!(machine.previous(), "hostspired 1.0.0");

    // Installing again, and a newer installed command, wait until 2.0.0 has worked.
    write_program(&newer, "hostspired 3.0.0");
    assert_eq!(
        place_copy(&machine.paths, &newer, "3.0.0").unwrap(),
        Placed::Deferred
    );
    machine.install("hostspired 3.0.0");
    let on_trial = machine.updater("2.0.0");
    assert!(on_trial.check_installed(&TextVersion).unwrap().is_none());
    assert_eq!(machine.registered(), "hostspired 2.0.0");
    assert_eq!(machine.previous(), "hostspired 1.0.0");

    // Once it has, the next copy keeps it as the previous one.
    assert!(on_trial.confirm().unwrap());
    assert_eq!(
        place_copy(&machine.paths, &newer, "3.0.0").unwrap(),
        Placed::Replaced
    );
    assert_eq!(machine.registered(), "hostspired 3.0.0");
    assert_eq!(machine.previous(), "hostspired 2.0.0");
    assert_eq!(
        place_copy(&machine.paths, &newer, "3.0.0").unwrap(),
        Placed::Unchanged
    );
}

// Mistake caught: the service running a command that the user did not install or that someone else
// can replace: a relative path found through a folder that anyone can write to, or a file outside
// the user's own home. The service says so, without a path, so that `status` can show it, and
// follows the command again once it is as it should be.
#[test]
#[cfg_attr(miri, ignore)]
fn an_installed_command_that_is_not_an_absolute_path_inside_the_home_is_not_followed() {
    let machine = Machine::new();
    machine.install("hostspired 2.0.0");
    let elsewhere = tempfile::tempdir().unwrap();
    let outside = machine.updater("1.0.0").with_home(elsewhere.path());

    assert!(outside.check_installed(&TextVersion).unwrap().is_none());
    let reason = attention(&machine.paths).expect("the refusal is recorded");
    assert!(reason.contains("outside the home folder"), "{reason}");
    assert!(
        !reason.contains(machine.root.path().to_string_lossy().as_ref()),
        "the text names no path: {reason}"
    );
    assert_eq!(machine.registered(), "hostspired 1.0.0");

    write_installed_command(&machine.paths, Path::new("installed-hostspired")).unwrap();
    assert!(
        machine
            .updater("1.0.0")
            .check_installed(&TextVersion)
            .unwrap()
            .is_none()
    );
    let reason = attention(&machine.paths).expect("the refusal is recorded");
    assert!(reason.contains("not an absolute path"), "{reason}");
    assert_eq!(machine.registered(), "hostspired 1.0.0");

    write_installed_command(&machine.paths, &machine.installed).unwrap();
    assert!(
        machine
            .updater("1.0.0")
            .check_installed(&TextVersion)
            .unwrap()
            .is_some()
    );
    assert_eq!(attention(&machine.paths), None);
    assert_eq!(machine.registered(), "hostspired 2.0.0");
}

// Mistake caught: a command in a folder that another user can write to being followed, which lets
// them put a program of their own where the service runs it from.
#[cfg(unix)]
#[test]
#[cfg_attr(miri, ignore)]
fn an_installed_command_in_a_folder_that_others_can_write_is_not_followed_until_they_cannot() {
    use std::os::unix::fs::PermissionsExt;

    let machine = Machine::new();
    let folder = machine.root.path().join("bin");
    create_private_dir(&folder).unwrap();
    let command = folder.join("installed-hostspired");
    write_program(&command, "hostspired 2.0.0");
    write_installed_command(&machine.paths, &command).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o777)).unwrap();

    let updater = machine.updater("1.0.0");
    assert!(updater.check_installed(&TextVersion).unwrap().is_none());
    let reason = attention(&machine.paths).expect("the refusal is recorded");
    assert!(reason.contains("other users"), "{reason}");
    assert_eq!(machine.registered(), "hostspired 1.0.0");

    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(updater.check_installed(&TextVersion).unwrap().is_some());
    assert_eq!(machine.registered(), "hostspired 2.0.0");
}

/// A cargo home in which hostspire was installed, with the installed command in its `bin` folder.
fn cargo_home_with_hostspire(machine: &Machine) -> PathBuf {
    let home = machine.root.path().join("cargo-home");
    create_private_dir(&home.join("bin")).unwrap();
    fs::write(
        home.join(".crates2.json"),
        r#"{"installs":{"hostspire 1.0.0 (registry+https://example.invalid/index)":{}}}"#,
    )
    .unwrap();
    let installed = home.join("bin").join("installed-hostspired");
    write_program(&installed, "hostspired 1.0.0");
    write_installed_command(&machine.paths, &installed).unwrap();
    home
}

// Mistake caught: an automatic installation that runs when it must not: not allowed by the
// configuration, while a game or a build runs, for a copy that a package manager installed, or for
// a release that is not stable. Each of these changes a machine that the person is using.
#[test]
#[cfg_attr(miri, ignore)]
fn a_release_is_installed_only_when_every_rule_allows_it() {
    let machine = Machine::new();
    let now = OffsetDateTime::UNIX_EPOCH;
    let stable = Version::parse("2.0.0").unwrap();

    // Hostspire was not installed with cargo: its owner updates it.
    let elsewhere = machine.updater("1.0.0");
    elsewhere.record_lookup(now, Some(&stable)).unwrap();
    assert_eq!(elsewhere.plan(now, true, false).install, None);

    let home = cargo_home_with_hostspire(&machine);
    let updater = machine.updater("1.0.0").with_cargo_home(&home);
    assert_eq!(updater.plan(now, true, false).install, Some(stable.clone()));
    assert_eq!(
        updater.plan(now, false, false).install,
        None,
        "not in auto mode"
    );
    assert_eq!(
        updater.plan(now, true, true).install,
        None,
        "while a game or a build runs"
    );

    let beta = Version::parse("3.0.0-beta.1").unwrap();
    updater.record_lookup(now, Some(&beta)).unwrap();
    assert_eq!(
        updater.plan(now, true, false).install,
        None,
        "a release that is not stable"
    );
}

// Mistake caught: an installation that failed, or that is not finished, being started again at
// every check, which would run cargo all day.
#[test]
#[cfg_attr(miri, ignore)]
fn a_release_is_installed_at_most_once_a_day() {
    let machine = Machine::new();
    let home = cargo_home_with_hostspire(&machine);
    let updater = machine.updater("1.0.0").with_cargo_home(&home);
    let now = OffsetDateTime::UNIX_EPOCH;
    updater
        .record_lookup(now, Some(&Version::parse("2.0.0").unwrap()))
        .unwrap();
    assert!(updater.plan(now, true, false).install.is_some());

    updater.record_install(now).unwrap();

    let later = now + time::Duration::hours(23);
    assert_eq!(updater.plan(later, true, false).install, None);
    assert!(
        !updater.plan(later, true, false).lookup,
        "nor is the lookup repeated"
    );
    let next_day = now + time::Duration::hours(25);
    assert!(updater.plan(next_day, true, false).install.is_some());
}
