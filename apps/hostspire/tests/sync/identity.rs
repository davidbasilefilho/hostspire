//! The machine id and the detection of a cloned disk.

use super::common::TempDir;
use super::sync::{Identity, SyncError};

#[test]
#[cfg_attr(miri, ignore)]
fn the_id_is_kept_until_the_hardware_changes_and_the_fingerprint_stays_local() {
    // Catches an id that changes on every start, a cloned disk that keeps the id of the original,
    // and a hardware identifier stored in the clear.
    let dir = TempDir::new("identity");
    let fingerprint = "board-serial-0042";

    let first = Identity::resolve(dir.path(), fingerprint).unwrap();
    assert!(!first.reissued);
    assert_eq!(Identity::resolve(dir.path(), fingerprint).unwrap(), first);

    let cloned = Identity::resolve(dir.path(), "another-board").unwrap();
    assert!(cloned.reissued);
    assert_ne!(cloned.machine, first.machine);
    assert_eq!(cloned.replaced, Some(first.machine));
    assert_eq!(
        Identity::resolve(dir.path(), "another-board")
            .unwrap()
            .machine,
        cloned.machine
    );

    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!text.contains(fingerprint) && !text.contains("another-board"));
    }
}

#[test]
#[cfg_attr(miri, ignore)]
fn a_fingerprint_that_says_nothing_never_issues_a_new_id() {
    // Catches a hardware read that failed once (an empty fingerprint) creating a new machine, with a
    // branch of its own, and an id issued before the hardware was read being replaced by the first
    // real fingerprint.
    let dir = TempDir::new("identity-empty");
    let known = Identity::resolve(dir.path(), "board|cpu").unwrap();
    for nothing in ["", "||", " | "] {
        assert_eq!(
            Identity::resolve(dir.path(), nothing).unwrap(),
            known,
            "{nothing:?}"
        );
    }
    assert_eq!(Identity::resolve(dir.path(), "board|cpu").unwrap(), known);

    let early = TempDir::new("identity-early");
    let issued = Identity::resolve(early.path(), "||").unwrap();
    let adopted = Identity::resolve(early.path(), "board|cpu").unwrap();
    assert_eq!(adopted, issued);
    assert!(
        Identity::resolve(early.path(), "other-board|cpu")
            .unwrap()
            .reissued,
        "the first real fingerprint is the one a clone is told from"
    );
}

#[test]
#[cfg_attr(miri, ignore)]
fn peeking_reads_the_id_without_creating_or_changing_anything() {
    // Catches a question about the id, asked by a command that only reads, giving the machine an
    // id before it ever synchronised.
    let dir = TempDir::new("identity-peek");
    assert_eq!(Identity::peek(dir.path()), None);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    let issued = Identity::resolve(dir.path(), "board|cpu").unwrap();
    assert_eq!(Identity::peek(dir.path()), Some(issued.machine));

    std::fs::write(dir.path().join("machine-id.json"), "{ damaged").unwrap();
    assert_eq!(Identity::peek(dir.path()), None);
}

#[test]
#[cfg_attr(miri, ignore)]
fn a_damaged_identity_is_reported_and_never_replaced_by_a_guess() {
    // Catches a damaged file silently replaced by a new id, which would split one machine in two.
    let dir = TempDir::new("identity-damaged");
    let path = dir.path().join("machine-id.json");
    std::fs::write(&path, "{ damaged").unwrap();

    assert!(matches!(
        Identity::resolve(dir.path(), "board"),
        Err(SyncError::Identity)
    ));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ damaged");
}
