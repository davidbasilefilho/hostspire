//! Listing, pulling and reading the other machines, with real git and local bare repositories.

use std::ops::ControlFlow;

use super::common::{Machine, World, entries, hour_file, names, summary};
use super::model::{SYNC_FORMAT, Uuid};
use super::sync::{Document, ReadReport, Selection, Skipped, SyncError};

/// Reads every document of a pulled machine.
fn read(machine: &Machine, id: Uuid) -> (Vec<Document>, ReadReport) {
    let mut documents = Vec::new();
    let report = machine
        .sync
        .documents(id, |document| {
            documents.push(document);
            ControlFlow::Continue(())
        })
        .unwrap();
    (documents, report)
}

#[test]
#[cfg_attr(miri, ignore)]
fn a_pull_fetches_only_the_machines_asked_for_and_checks_out_nothing() {
    // Catches a pull that downloads every machine, writes files from the remote, or does not
    // give back exactly what was published; names are read with and without partial fetches.
    for partial in [false, true] {
        let world = World::new("pull", "");
        let remote = world.bare_remote("data");
        if partial {
            world.git(&remote, &["config", "uploadpack.allowFilter", "true"]);
            world.git(
                &remote,
                &["config", "uploadpack.allowAnySHA1InWant", "true"],
            );
        }
        let url = world.url(&remote);
        let mut a = Machine::new(&world, &url, "a", &[(0, 0)]);
        let mut b = Machine::new(&world, &url, "b", &[(0, 0), (1, 0)]);
        a.setup().unwrap();
        a.publish().unwrap();
        b.publish().unwrap();
        let reader = Machine::new(&world, &url, "reader", &[]);
        reader.setup().unwrap();

        let listed = reader.sync.machines().unwrap();
        let ids: Vec<Uuid> = listed.iter().map(|machine| machine.id).collect();
        assert_eq!(listed.len(), 2);
        assert!(ids.contains(&a.id) && ids.contains(&b.id));
        assert!(
            listed
                .iter()
                .all(|machine| machine.name.as_deref() == Some("Desk") && !machine.pulled),
            "names come from machine.json (partial fetch: {partial})"
        );

        let pulled = reader.sync.pull(&Selection::Machines(vec![a.id])).unwrap();
        assert_eq!(pulled.fetched, vec![a.id]);
        assert!(pulled.failed.is_empty() && pulled.missing.is_empty());

        let b_tip = world.git(
            &remote,
            &["rev-parse", format!("refs/heads/{}", b.branch()).as_str()],
        );
        assert!(
            !world.git_succeeds(&reader.repo(), &["cat-file", "-e", b_tip.as_str()]),
            "an object of the other machine was fetched"
        );
        assert!(matches!(
            reader.sync.documents(b.id, |_| ControlFlow::Continue(())),
            Err(SyncError::NotPulled)
        ));

        let (documents, report) = read(&reader, a.id);
        assert_eq!(report, ReadReport::default());
        assert_eq!(
            documents,
            vec![
                Document::Machine(summary(a.id)),
                Document::Hour(hour_file(a.id, 0, 0)),
            ]
        );
        assert_eq!(
            entries(&reader.dir.path().join("sync")),
            names(&["lock", "names.git", "repo.git"]),
            "the clone has no checked-out files"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore)]
fn a_hostile_branch_harms_nothing_and_does_not_stop_the_others() {
    // Catches links, unexpected paths, oversized files, unknown versions and damaged or
    // misattributed files being followed, trusted or fatal; and one bad machine hiding a good one.
    let world = World::new("hostile", "");
    let remote = world.bare_remote("data");
    let url = world.url(&remote);
    let mut honest = Machine::new(&world, &url, "honest", &[(0, 0)]);
    honest.setup().unwrap();
    honest.publish().unwrap();

    let hostile = Uuid::new_v4();
    let stranger = Uuid::new_v4();
    let good = hour_file(hostile, 10, 0).encode().unwrap();
    let newer = String::from_utf8(good.clone()).unwrap().replacen(
        &format!("\"format\": {SYNC_FORMAT}"),
        "\"format\": 99",
        1,
    );
    let oversized = vec![b' '; 4096];
    let foreign = hour_file(stranger, 9, 0).encode().unwrap();
    let machine_json = serde_json::to_vec(&summary(hostile)).unwrap();
    let files: Vec<(&str, &str, &[u8])> = vec![
        ("machine.json", "100644", machine_json.as_slice()),
        ("hours/2026/03/02/10.json", "100644", good.as_slice()),
        (
            "hours/2026/03/02/05.json",
            "120000",
            &b"../../../../outside"[..],
        ),
        ("hours/2026/03/02/06.json", "100644", oversized.as_slice()),
        ("hours/2026/03/02/07.json", "100644", newer.as_bytes()),
        ("hours/2026/03/02/08.json", "100644", &b"{ not json"[..]),
        ("hours/2026/03/02/09.json", "100644", foreign.as_slice()),
        ("etc/passwd", "100644", &b"root"[..]),
        ("hours/2026/13/40/99.json", "100644", good.as_slice()),
    ];
    let commit = world.commit(&remote, &files, &[]);
    world.point(&remote, &format!("machines/{hostile}"), &commit);

    let reader = Machine::reader(&world, &url, "reader", 1024);
    let pulled = reader
        .sync
        .pull(&Selection::Machines(vec![hostile, honest.id]))
        .unwrap();
    assert_eq!(pulled.fetched.len(), 2);

    let (documents, report) = read(&reader, hostile);
    assert_eq!(
        documents,
        vec![
            Document::Machine(summary(hostile)),
            Document::Hour(hour_file(hostile, 10, 0)),
        ]
    );
    let skipped: Vec<(&str, &str)> = report
        .skipped
        .iter()
        .map(|Skipped { path, reason }| (path.as_str(), *reason))
        .collect();
    let mut expected = vec![
        ("hours/2026/03/02/06.json", "larger than the limit"),
        (
            "hours/2026/03/02/07.json",
            "written in a newer format than this version reads",
        ),
        ("hours/2026/03/02/08.json", "not a valid file of its kind"),
        (
            "hours/2026/03/02/09.json",
            "does not belong to this machine or hour",
        ),
    ];
    let mut found = skipped.clone();
    expected.sort_unstable();
    found.sort_unstable();
    assert_eq!(found, expected);
    assert_eq!(report.ignored, 3, "the link and the two unexpected paths");

    let (documents, report) = read(&reader, honest.id);
    assert_eq!(documents.len(), 2);
    assert_eq!(report, ReadReport::default());
    assert!(!reader.dir.path().join("outside").exists());
    assert!(!reader.dir.path().join("sync").join("outside").exists());
}
