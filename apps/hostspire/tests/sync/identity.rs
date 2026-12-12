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
