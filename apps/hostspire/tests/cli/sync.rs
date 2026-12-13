//! `sync`: nothing is published, saved or created unless the command that names it is run.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use hostspire::store::Lifecycle;
use time::OffsetDateTime;

use super::common::{Home, seed};

/// Every file under `dir` with its content, except the side files that SQLite keeps beside a
/// database that is open, which come and go with readers.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, base: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, base, found);
                continue;
            }
            let name = path.strip_prefix(base).unwrap().display().to_string();
            if !["-wal", "-shm", "-journal"]
                .iter()
                .any(|end| name.ends_with(end))
            {
                found.insert(name, fs::read(&path).unwrap());
            }
        }
    }
    let mut found = BTreeMap::new();
    if dir.exists() {
        walk(dir, dir, &mut found);
    }
    found
}

fn paths_of(envelope: &serde_json::Value) -> Vec<String> {
    envelope["data"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap().to_owned())
        .collect()
}

// Mistake caught: a preview that issues the id of the machine, creates the synchronisation folder
// or marks hours as published, so that looking at what would be sent already changes what is sent.
#[test]
#[cfg_attr(miri, ignore)]
fn a_preview_lists_what_would_be_published_and_changes_nothing() {
    let home = Home::empty();
    seed(&home);
    let before = snapshot(&home.data_dir());

    let first = home.envelope(&["sync", "preview"]);
    let second = home.envelope(&["sync", "preview"]);

    let after = snapshot(&home.data_dir());
    assert!(
        before == after,
        "the data folder changed: {:?} became {:?}",
        before.keys(),
        after.keys()
    );
    assert!(
        !after
            .keys()
            .any(|name| name.contains("machine-id") || name.starts_with("sync"))
    );
    let paths = paths_of(&first);
    assert!(!paths.is_empty(), "the seeded hours are waiting: {first}");
    assert_eq!(
        paths,
        paths_of(&second),
        "the second preview shows the same files"
    );
    assert_eq!(first["data"]["machine_id_issued"], false);
    for file in first["data"]["files"].as_array().unwrap() {
        let content: serde_json::Value =
            serde_json::from_str(file["content"].as_str().unwrap()).unwrap();
        assert!(content.is_object(), "a file is plain JSON: {file}");
    }
}

// Mistake caught: a preview that follows a configuration changed a moment ago without a word, while
// the service goes on publishing with the settings it started with, so that a person believes that
// something stays on the machine that does not.
#[test]
#[cfg_attr(miri, ignore)]
fn a_preview_says_when_the_service_still_uses_older_settings() {
    let home = Home::empty();
    seed(&home);
    let now = OffsetDateTime::now_utc();
    home.store().heartbeat(now).unwrap();
    home.store().set_state(Lifecycle::Running, now).unwrap();
    let instance = home.data_dir().join("hostspire.instance");
    fs::write(&instance, "an instance").unwrap();
    let configuration = home.config_file();
    fs::create_dir_all(configuration.parent().unwrap()).unwrap();
    fs::write(&configuration, "[sync]\ninclude_processes = false\n").unwrap();
    let started = SystemTime::now() - Duration::from_secs(600);
    let written = |file: &Path, at: SystemTime| {
        let file = fs::File::options().write(true).open(file).unwrap();
        file.set_modified(at).unwrap();
    };
    let warned = || {
        let envelope = home.envelope(&["sync", "preview", "--list"]);
        envelope["notes"].to_string().contains("service restart")
    };

    written(&instance, started);
    written(&configuration, started + Duration::from_secs(60));
    assert!(warned(), "the file changed after the service started");

    written(&configuration, started - Duration::from_secs(60));
    assert!(!warned(), "the service started with this file");
}

// Mistake caught: a command that publishes, fetches or writes before synchronisation was set up,
// instead of saying how to set it up.
#[test]
#[cfg_attr(miri, ignore)]
fn without_a_repository_the_sync_commands_change_nothing_and_name_the_setup() {
    let home = Home::empty();

    for args in [
        &["sync", "now"][..],
        &["sync", "machines"],
        &["sync", "pull", "--all"],
    ] {
        let run = home.run(args);

        assert_eq!(run.code, 1, "`{}`: {}", args.join(" "), run.stderr);
        assert!(run.stdout.is_empty(), "{}", run.stdout);
        assert!(
            run.stderr.contains("hostspire sync setup"),
            "{}",
            run.stderr
        );
    }
    assert!(!home.data_dir().exists(), "nothing was created");
    let status = home.envelope(&["sync", "status"]);
    assert_eq!(status["data"]["configured"], false);
}

// Mistake caught: an address that is refused still being saved in the configuration, which would
// make every later start try to publish to it.
#[test]
#[cfg_attr(miri, ignore)]
fn an_address_that_is_refused_is_not_saved() {
    let home = Home::empty();

    let run = home.run(&["sync", "setup", "http://example.com/data.git"]);

    assert_eq!(run.code, 2, "{}", run.stderr);
    assert!(
        run.stderr.contains("https"),
        "the fix is named: {}",
        run.stderr
    );
    assert!(!home.config_file().exists(), "no configuration was written");
}
