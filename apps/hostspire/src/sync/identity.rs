//! The machine id, and the detection of a disk that was cloned to another machine.

use std::io::{ErrorKind, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::error::io;
use super::{Inventory, SyncError, Uuid};

/// The name of the identity file inside the folder given to [`Identity::resolve`].
const FILE: &str = "machine-id.json";

/// Who this machine is in the data repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    /// The machine id: a random UUID, created on the first run and kept.
    pub machine: Uuid,
    /// Whether a new id was issued by this call because the hardware changed, which means the disk
    /// was cloned to another machine. Data frozen under the old id has to be published under the
    /// new one.
    pub reissued: bool,
    /// The id that was replaced, when `reissued`.
    pub replaced: Option<Uuid>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    machine: Uuid,
    /// A hash of the machine id and the hardware fingerprint. It never leaves the machine. Empty
    /// while no fingerprint was known when the id was issued.
    fingerprint: String,
}

impl Identity {
    /// The id of this machine, created on the first call.
    ///
    /// `dir` is a local folder that is never synchronised. `fingerprint` describes the hardware in a
    /// way that stays the same on this machine and differs on another one, such as the one
    /// [`fingerprint`] makes from an inventory; only a hash of it is stored, in `dir`. When the stored
    /// hash does not match, the disk was cloned: a new id is issued and the call says so.
    ///
    /// A fingerprint that says nothing (empty, or only separators and spaces, as an inventory that
    /// was not read yet gives) never issues a new id and never replaces what is stored: the id is
    /// kept, and the first real fingerprint that follows is adopted for it.
    ///
    /// # Errors
    ///
    /// [`SyncError::Io`] when the file cannot be read or written, and [`SyncError::Identity`] when it
    /// is damaged; no id is guessed then, because a wrong one would split a machine's history.
    pub fn resolve(dir: &Path, fingerprint: &str) -> Result<Identity, SyncError> {
        let path = dir.join(FILE);
        let known = says_something(fingerprint);
        match std::fs::read(&path) {
            Ok(bytes) => {
                let stored: Stored =
                    serde_json::from_slice(&bytes).map_err(|_| SyncError::Identity)?;
                let kept = Identity {
                    machine: stored.machine,
                    reissued: false,
                    replaced: None,
                };
                if !known {
                    return Ok(kept);
                }
                if stored.fingerprint.is_empty() {
                    save(dir, &path, stored.machine, fingerprint)?;
                    return Ok(kept);
                }
                if stored.fingerprint == hash(stored.machine, fingerprint) {
                    return Ok(kept);
                }
                let machine = Uuid::new_v4();
                save(dir, &path, machine, fingerprint)?;
                tracing::warn!(
                    "the hardware changed since the machine id was issued; a new id was issued"
                );
                Ok(Identity {
                    machine,
                    reissued: true,
                    replaced: Some(stored.machine),
                })
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let machine = Uuid::new_v4();
                save(dir, &path, machine, fingerprint)?;
                Ok(Identity {
                    machine,
                    reissued: false,
                    replaced: None,
                })
            }
            Err(error) => Err(io("the machine identity could not be read")(error)),
        }
    }

    /// The id this machine has been given, read without creating or changing anything. `None` until
    /// the first call of [`Identity::resolve`] gave it one, and when the file is damaged.
    #[must_use]
    pub fn peek(dir: &Path) -> Option<Uuid> {
        let bytes = std::fs::read(dir.join(FILE)).ok()?;
        serde_json::from_slice::<Stored>(&bytes)
            .ok()
            .map(|stored| stored.machine)
    }
}

/// What tells this machine from another without naming a person: the board and the processor.
///
/// It is the rule the service and the commands that publish by hand must share, or the history of
/// one machine would split in two. An inventory that was not read yet gives a fingerprint that says
/// nothing, which [`Identity::resolve`] ignores.
#[must_use]
pub fn fingerprint(inventory: &Inventory) -> String {
    format!(
        "{}|{}|{}",
        inventory.board.vendor.as_deref().unwrap_or_default(),
        inventory.board.model.as_deref().unwrap_or_default(),
        inventory.cpu.model,
    )
}

/// The name other machines see for this one: the configured name without the spaces around it, or
/// `machine-` and the start of the id when none is configured.
#[must_use]
pub fn display_name(configured: &str, machine: Uuid) -> String {
    let name = configured.trim();
    if name.is_empty() {
        let short: String = machine.simple().to_string().chars().take(8).collect();
        format!("machine-{short}")
    } else {
        name.to_owned()
    }
}

/// Whether a fingerprint holds anything but separators and spaces.
fn says_something(fingerprint: &str) -> bool {
    fingerprint.chars().any(|c| c != '|' && !c.is_whitespace())
}

fn save(dir: &Path, path: &Path, machine: Uuid, fingerprint: &str) -> Result<(), SyncError> {
    std::fs::create_dir_all(dir).map_err(io("the identity folder could not be created"))?;
    let stored = Stored {
        machine,
        fingerprint: if says_something(fingerprint) {
            hash(machine, fingerprint)
        } else {
            String::new()
        },
    };
    let bytes = serde_json::to_vec(&stored).map_err(|_| SyncError::Identity)?;
    let temporary = path.with_extension("tmp");
    const WRITING: &str = "the machine identity could not be written";
    // The bytes reach the disk before the name does, so a power cut leaves the old id or the new one,
    // never an empty file that would read as damaged.
    let mut file = std::fs::File::create(&temporary).map_err(io(WRITING))?;
    file.write_all(&bytes).map_err(io(WRITING))?;
    file.sync_all().map_err(io(WRITING))?;
    drop(file);
    std::fs::rename(&temporary, path).map_err(io(WRITING))
}

/// A 128-bit FNV-1a style hash of the id and the fingerprint. It tells hardware apart; it is not a
/// security measure, and it is stored only on the machine.
fn hash(machine: Uuid, fingerprint: &str) -> String {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut low: u64 = 0xcbf2_9ce4_8422_2325;
    let mut high: u64 = 0x8422_2325_cbf2_9ce4;
    for byte in machine
        .as_bytes()
        .iter()
        .chain(fingerprint.as_bytes().iter())
    {
        low = (low ^ u64::from(*byte)).wrapping_mul(PRIME);
        high = (high ^ u64::from(*byte)).wrapping_mul(PRIME).rotate_left(5);
    }
    format!("{high:016x}{low:016x}")
}
