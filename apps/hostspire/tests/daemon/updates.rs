//! Updates: noticing a newer installed command, swapping it in, going back when it does not start,
//! and installing a release only when every rule allows it.
//!
//! The copies here are small text files whose last word is their version, and a fake probe reads
//! it, so that nothing is run and every system takes the same path.

use std::fs;
use std::path::{Path, PathBuf};

use hostspire::daemon::update::{
    Probe, Start, UpdateError, Updater, rolled_back_event, updated_event, write_installed_command,
};
use hostspire::paths::Paths;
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

/// A data folder with the registered copy at version 1.0.0 and an installed command beside it.
struct Machine {
    _root: tempfile::TempDir,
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
        fs::create_dir_all(paths.bin_dir()).unwrap();
        write_program(&paths.service_executable(), "hostspired 1.0.0");
        let installed = root.path().join("installed-hostspired");
        write_program(&installed, "hostspired 1.0.0");
        write_installed_command(&paths, &installed).unwrap();
        Machine {
            _root: root,
            paths,
            installed,
        }
    }

    /// What a package manager does: puts another file in place of the installed command.
    fn install(&self, text: &str) {
        write_program(&self.installed, text);
    }

    fn registered(&self) -> String {
        fs::read_to_string(self.paths.service_executable()).unwrap()
    }

    fn updater(&self, running: &str) -> Updater {
        Updater::new(&self.paths, running).unwrap()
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

/// A cargo home in which hostspire was installed, with the installed command in its `bin` folder.
fn cargo_home_with_hostspire(machine: &Machine) -> PathBuf {
    let home = machine.paths.data_dir().join("cargo-home");
    fs::create_dir_all(home.join("bin")).unwrap();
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

// Mistake caught: an update that leaves no trace, so that a change in the readings after it cannot
// be traced to the new version, or one that names only one of the two versions.
#[test]
fn each_change_of_version_is_an_event_with_both_versions() {
    let at = OffsetDateTime::UNIX_EPOCH;

    let updated = updated_event("1.0.0", "2.0.0", at);
    let rolled_back = rolled_back_event("2.0.0", "1.0.0", at);

    for event in [&updated, &rolled_back] {
        assert!(event.summary.contains("1.0.0"), "{}", event.summary);
        assert!(event.summary.contains("2.0.0"), "{}", event.summary);
        assert_eq!(event.source, "hostspire");
    }
    assert_ne!(updated.key, rolled_back.key);
}
