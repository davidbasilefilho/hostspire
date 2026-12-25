//! Setup and publication, with real git and local bare repositories as remotes.

use std::sync::Barrier;

use time::Duration;

use super::common::{
    Machine, NOW, START, World, hour_file, hour_files, inventory_file, names, walk,
};
use super::model::Uuid;
use super::sync::{self, Outcome, Setup, SyncError};

/// What a repository refuses or accepts is decided by its refs, so the tests compare them whole.
fn refs(world: &World, remote: &std::path::Path) -> String {
    world.git(
        remote,
        &["for-each-ref", "--format=%(refname) %(objectname)"],
    )
}

#[test]
#[cfg_attr(miri, ignore)]
fn setup_marks_an_empty_repository_once_and_publishing_never_writes_main_again() {
    // Catches a setup that rewrites main on every run, and a publication that touches main.
    let world = World::new("setup", "");
    let remote = world.bare_remote("data");
    let mut machine = Machine::new(&world, &world.url(&remote), "setup", &[(0, 0)]);

    assert_eq!(machine.setup().unwrap(), Setup::Created);
    let main = world.git(&remote, &["rev-parse", "refs/heads/main"]);
    assert_eq!(
        world.files(&remote, "refs/heads/main"),
        names(&[".hostspire-data", "README.md"])
    );

    assert_eq!(machine.setup().unwrap(), Setup::Existing);
    machine.publish().unwrap();
    assert_eq!(world.git(&remote, &["rev-parse", "refs/heads/main"]), main);
}

#[test]
#[cfg_attr(miri, ignore)]
fn a_repository_that_is_not_hostspire_data_is_refused_and_left_alone() {
    // Catches writing into somebody else's repository, publishing before setup, and reading data of
    // a newer format as if it were this one.
    let world = World::new("foreign", "");

    let empty = world.bare_remote("empty");
    let mut machine = Machine::new(&world, &world.url(&empty), "empty", &[(0, 0)]);
    assert!(matches!(machine.publish(), Err(SyncError::NotSetUp)));
    assert_eq!(refs(&world, &empty), "");

    let foreign = world.bare_remote("foreign");
    let notes = &b"my notes"[..];
    let commit = world.commit(&foreign, &[("README.md", "100644", notes)], &[]);
    world.point(&foreign, "main", &commit);
    let mut machine = Machine::new(&world, &world.url(&foreign), "foreign", &[(0, 0)]);
    let before = refs(&world, &foreign);
    assert!(matches!(machine.setup(), Err(SyncError::ForeignRemote)));
    assert!(matches!(machine.publish(), Err(SyncError::ForeignRemote)));
    assert_eq!(refs(&world, &foreign), before);

    let newer = world.bare_remote("newer");
    let marker = &br#"{"format":99}"#[..];
    let commit = world.commit(&newer, &[(".hostspire-data", "100644", marker)], &[]);
    world.point(&newer, "main", &commit);
    let mut machine = Machine::new(&world, &world.url(&newer), "newer", &[(0, 0)]);
    assert!(matches!(
        machine.publish(),
        Err(SyncError::NewerFormat { found: 99, .. })
    ));
}

#[test]
#[cfg_attr(miri, ignore)]
fn two_machines_publishing_at_once_to_one_repository_both_succeed() {
    // Catches machines that share a branch or a path, where one of two simultaneous pushes would be
    // refused, and files written at the wrong path, late data included.
    let world = World::new("race", "");
    let remote = world.bare_remote("data");
    let url = world.url(&remote);
    let mut first = Machine::new(&world, &url, "first", &[(0, 0), (1, 0), (1, 1)]);
    let mut second = Machine::new(&world, &url, "second", &[(0, 0)]);
    first.setup().unwrap();

    // Both leave together, so the two pushes are in flight at the same time.
    let barrier = Barrier::new(2);
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| {
            barrier.wait();
            first.publish()
        });
        let b = scope.spawn(|| {
            barrier.wait();
            second.publish()
        });
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!(
        a.unwrap(),
        Outcome::Synchronised {
            files: 3,
            remaining: 0
        }
    );
    assert_eq!(
        b.unwrap(),
        Outcome::Synchronised {
            files: 1,
            remaining: 0
        }
    );

    assert_eq!(
        world.files(&remote, &format!("refs/heads/{}", first.branch())),
        names(&[
            "machine.json",
            "hours/2026/03/02/00.json",
            "hours/2026/03/02/01.json",
            "hours/2026/03/02/01.1.json",
        ])
    );
    assert_eq!(
        world.files(&remote, &format!("refs/heads/{}", second.branch())),
        names(&["machine.json", "hours/2026/03/02/00.json"])
    );
    assert!(first.source.hours.is_empty() && second.source.hours.is_empty());
}

#[test]
#[cfg_attr(miri, ignore)]
fn a_publication_interrupted_after_the_push_publishes_nothing_twice() {
    // Catches a retry that commits or pushes the same hour again when the store was not told that
    // the first push succeeded.
    let world = World::new("interrupted", "");
    let remote = world.bare_remote("data");
    let mut machine = Machine::new(&world, &world.url(&remote), "interrupted", &[(0, 0)]);
    machine.setup().unwrap();
    let branch = format!("refs/heads/{}", machine.branch());

    machine.source.fail_next_confirmation = true;
    assert!(matches!(machine.publish(), Err(SyncError::Source(_))));
    assert_eq!(machine.source.hours.len(), 1, "still pending");
    let tip = world.git(&remote, &["rev-parse", branch.as_str()]);

    assert_eq!(
        machine.publish().unwrap(),
        Outcome::Synchronised {
            files: 0,
            remaining: 0
        }
    );
    assert!(machine.source.hours.is_empty(), "now confirmed");
    assert_eq!(world.git(&remote, &["rev-parse", branch.as_str()]), tip);
    assert_eq!(
        world.git(&remote, &["rev-list", "--count", branch.as_str()]),
        "1"
    );
}

/// A machine whose branch moved on without its local clone knowing: the same machine published
/// hour 1 from another folder, so the clone of `first` holds an older tip than the remote.
fn restored_backup(world: &World, remote: &std::path::Path) -> (Machine, String) {
    let url = world.url(remote);
    let id = Uuid::new_v4();
    let mut first = Machine::with_id(world, &url, "first", id, &[(0, 0)]);
    first.setup().unwrap();
    first.publish().unwrap();
    let mut elsewhere = Machine::with_id(world, &url, "elsewhere", id, &[(0, 0), (1, 0)]);
    elsewhere.publish().unwrap();
    let tip = world.git(
        remote,
        &[
            "rev-parse",
            format!("refs/heads/{}", first.branch()).as_str(),
        ],
    );
    (first, tip)
}

#[test]
#[cfg_attr(miri, ignore)]
fn a_restored_backup_continues_from_the_remote_tip_and_keeps_its_files() {
    // Catches a machine that, finding commits it does not know on its branch, forces its own
    // history over them, or drops the files they hold.
    let world = World::new("restored", "");
    let remote = world.bare_remote("data");
    let (mut first, known) = restored_backup(&world, &remote);
    let branch = format!("refs/heads/{}", first.branch());
    let before_hour_1 = world.blob(&remote, &known, "hours/2026/03/02/01.json");

    first.source.hours = hour_files(first.id, &[(0, 0), (1, 0), (2, 0)]);
    assert_eq!(
        first.publish().unwrap(),
        Outcome::Synchronised {
            files: 1,
            remaining: 0
        }
    );

    let tip = world.git(&remote, &["rev-parse", branch.as_str()]);
    assert!(world.git_succeeds(
        &remote,
        &["merge-base", "--is-ancestor", known.as_str(), tip.as_str()]
    ));
    assert_eq!(
        world.git(&remote, &["rev-list", "--count", tip.as_str()]),
        "3"
    );
    assert_eq!(
        world.files(&remote, &tip),
        names(&[
            "machine.json",
            "hours/2026/03/02/00.json",
            "hours/2026/03/02/01.json",
            "hours/2026/03/02/02.json",
        ])
    );
    assert_eq!(
        world.blob(&remote, &tip, "hours/2026/03/02/01.json"),
        before_hour_1
    );
    assert!(first.source.hours.is_empty());
}

#[test]
#[cfg_attr(miri, ignore)]
fn an_hour_whose_path_holds_other_content_goes_to_the_next_free_revision() {
    // Catches different content being dropped as already published, or replacing the file that
    // holds the path, after the store forgot what it had published (a restored database).
    let world = World::new("moved", "");
    let remote = world.bare_remote("data");
    let (mut first, known) = restored_backup(&world, &remote);
    let branch = format!("refs/heads/{}", first.branch());
    let original = world.blob(&remote, &known, "hours/2026/03/02/01.json");

    let mut changed = hour_file(first.id, 1, 0);
    changed.document.minutes[0].series[0].stats.sum = 1.0;
    first.source.hours = vec![changed.clone()];

    assert_eq!(
        first.publish().unwrap(),
        Outcome::Synchronised {
            files: 1,
            remaining: 0
        }
    );

    let tip = world.git(&remote, &["rev-parse", branch.as_str()]);
    assert_eq!(
        world.blob(&remote, &tip, "hours/2026/03/02/01.json"),
        original,
        "the published file is never replaced"
    );
    assert_eq!(
        world.blob(&remote, &tip, "hours/2026/03/02/01.1.json"),
        changed.encode().unwrap()
    );
    assert!(first.source.hours.is_empty(), "confirmed");
    assert_eq!(
        first.source.acknowledged.last().unwrap().hours,
        [(changed.document.hour, 0)],
        "under the identity the store gave it"
    );
}

#[test]
#[cfg_attr(miri, ignore)]
fn two_different_inventories_in_one_second_are_both_published() {
    // Catches the second of two inventories that fall in one second being dropped as published.
    let world = World::new("inventories", "");
    let remote = world.bare_remote("data");
    let mut machine = Machine::new(&world, &world.url(&remote), "inventories", &[]);
    machine.setup().unwrap();
    let branch = format!("refs/heads/{}", machine.branch());
    let first = inventory_file(START + Duration::hours(3), "Example CPU 1");
    let second = inventory_file(
        START + Duration::hours(3) + Duration::milliseconds(400),
        "Example CPU 2",
    );

    machine.source.inventories = vec![first.clone()];
    machine.publish().unwrap();
    machine.source.inventories = vec![second.clone()];
    machine.publish().unwrap();

    assert_eq!(
        world.files(&remote, &branch),
        names(&[
            "machine.json",
            "inventory/20260302T030000Z.json",
            "inventory/20260302T030001Z.json",
        ])
    );
    assert!(machine.source.inventories.is_empty(), "both confirmed");
    assert_eq!(
        machine.source.acknowledged.last().unwrap().inventories,
        [second.at]
    );
}

#[test]
#[cfg_attr(miri, ignore)]
fn what_the_store_still_holds_back_is_reported_as_remaining() {
    // Catches a step that reports nothing waiting while the store hands out a backlog in pieces,
    // which would stop the caller from publishing the rest without delay.
    let world = World::new("remaining", "");
    let remote = world.bare_remote("data");
    let mut machine = Machine::new(&world, &world.url(&remote), "remaining", &[(0, 0)]);
    machine.setup().unwrap();
    machine.source.remaining = 5;

    assert_eq!(
        machine.publish().unwrap(),
        Outcome::Synchronised {
            files: 1,
            remaining: 5
        }
    );
}

#[test]
#[cfg_attr(miri, ignore)]
fn a_step_that_was_cancelled_before_it_started_asks_the_store_for_nothing() {
    // Catches a cancelled step that still freezes documents in the store, which nothing would then
    // publish.
    let world = World::new("cancelled", "");
    let remote = world.bare_remote("data");
    let mut machine = Machine::new(&world, &world.url(&remote), "cancelled", &[(0, 0)]);
    machine.setup().unwrap();

    machine.sync.cancel_token().cancel();

    assert!(matches!(machine.publish(), Err(SyncError::Cancelled)));
    assert_eq!(machine.source.pending_calls, 0);
    assert_eq!(machine.source.hours.len(), 1);
}

#[test]
#[cfg_attr(miri, ignore)]
fn a_lock_left_by_a_killed_git_command_does_not_stop_the_next_step() {
    // Catches a stale reference lock, left when a git command is ended by a cancellation, failing
    // every later step of the folder.
    let world = World::new("stale-lock", "");
    let remote = world.bare_remote("data");
    let mut machine = Machine::new(&world, &world.url(&remote), "stale-lock", &[(0, 0)]);
    machine.setup().unwrap();
    machine.publish().unwrap();

    let lock = machine
        .repo()
        .join("refs")
        .join("heads")
        .join("machines")
        .join(format!("{}.lock", machine.id));
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    std::fs::write(&lock, b"").unwrap();
    machine.source.hours = hour_files(machine.id, &[(1, 0)]);

    assert_eq!(
        machine.publish().unwrap(),
        Outcome::Synchronised {
            files: 1,
            remaining: 0
        }
    );
    assert!(!lock.exists());

    // The names of the machines are read in a repository of their own, which has locks too.
    let name = |machine: &Machine| machine.sync.machines().unwrap()[0].name.clone();
    assert_eq!(name(&machine).as_deref(), Some("Desk"));
    let lock = machine
        .dir
        .path()
        .join("sync")
        .join("names.git")
        .join("refs")
        .join("names")
        .join(format!("{}.lock", machine.id));
    std::fs::write(&lock, b"").unwrap();
    machine.source.hours = hour_files(machine.id, &[(2, 0)]);
    machine.publish().unwrap();
    assert_eq!(name(&machine).as_deref(), Some("Desk"));
    assert!(!lock.exists());
}

#[test]
#[cfg_attr(miri, ignore)]
fn publishing_leaves_no_plain_copy_of_the_data_in_the_local_repository() {
    // Catches the stream given to git being left on disk as plain JSON, which would defeat keeping
    // the data compressed.
    let world = World::new("no-copy", "");
    let remote = world.bare_remote("data");
    let mut machine = Machine::new(&world, &world.url(&remote), "no-copy", &[(0, 0), (1, 0)]);
    machine.setup().unwrap();

    machine.publish().unwrap();

    for path in walk(&machine.repo()) {
        if path.starts_with("objects/") {
            continue;
        }
        let text = std::fs::read_to_string(machine.repo().join(&path)).unwrap_or_default();
        assert!(!text.contains("session_details"), "{path}");
    }
}

#[test]
#[cfg_attr(miri, ignore)]
fn an_unreachable_remote_is_not_an_error_and_leaves_the_store_untouched() {
    // Catches offline being reported as a failure that stops collection, or the store being asked
    // for documents that nothing will publish.
    let world = World::new("offline", "");
    let mut machine = Machine::new(&world, "http://127.0.0.1:1/data.git", "offline", &[(0, 0)]);

    let outcome = machine.publish().unwrap();
    assert_eq!(outcome, Outcome::Offline);
    assert!(outcome.needs_retry());
    assert_eq!(machine.source.pending_calls, 0);
    assert_eq!(machine.source.hours.len(), 1);
}

#[test]
#[cfg_attr(miri, ignore)]
fn the_preview_is_exactly_what_the_next_publication_writes() {
    // Catches a preview that differs from what is pushed, which would make the data impossible to
    // check beforehand, or one that freezes or confirms anything.
    let world = World::new("preview", "");
    let remote = world.bare_remote("data");
    let mut machine = Machine::new(&world, &world.url(&remote), "preview", &[(0, 0), (1, 0)]);
    machine.setup().unwrap();

    let shown = sync::preview(&mut machine.source, machine.id, NOW).unwrap();
    assert_eq!(machine.source.pending_calls, 0);
    assert!(machine.source.acknowledged.is_empty());
    assert_eq!(shown.len(), 3);

    machine.publish().unwrap();
    let branch = format!("refs/heads/{}", machine.branch());
    for (path, content) in &shown {
        assert_eq!(&world.blob(&remote, &branch, path), content, "{path}");
    }
}
