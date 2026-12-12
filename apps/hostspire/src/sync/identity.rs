//! The machine id, and the detection of a disk that was cloned to another machine.

use std::io::ErrorKind;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::error::io;
use super::{SyncError, Uuid};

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
    /// A hash of the machine id and the hardware fingerprint. It never leaves the machine.
    fingerprint: String,
}

impl Identity {
    /// The id of this machine, created on the first call.
    ///
    /// `dir` is a local folder that is never synchronised. `fingerprint` describes the hardware in a
    /// way that stays the same on this machine and differs on another one, such as a board identifier;
    /// only a hash of it is stored, in `dir`. When the stored hash does not match, the disk was
    /// cloned: a new id is issued and the call says so.
    ///
    /// # Errors
    ///
    /// [`SyncError::Io`] when the file cannot be read or written, and [`SyncError::Identity`] when it
    /// is damaged; no id is guessed then, because a wrong one would split a machine's history.
    pub fn resolve(dir: &Path, fingerprint: &str) -> Result<Identity, SyncError> {
        let path = dir.join(FILE);
        match std::fs::read(&path) {
            Ok(bytes) => {
                let stored: Stored =
                    serde_json::from_slice(&bytes).map_err(|_| SyncError::Identity)?;
                if stored.fingerprint == hash(stored.machine, fingerprint) {
                    return Ok(Identity {
                        machine: stored.machine,
                        reissued: false,
                        replaced: None,
                    });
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
}

fn save(dir: &Path, path: &Path, machine: Uuid, fingerprint: &str) -> Result<(), SyncError> {
    std::fs::create_dir_all(dir).map_err(io("the identity folder could not be created"))?;
    let stored = Stored {
        machine,
        fingerprint: hash(machine, fingerprint),
    };
    let bytes = serde_json::to_vec(&stored).map_err(|_| SyncError::Identity)?;
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, bytes).map_err(io("the machine identity could not be written"))?;
    std::fs::rename(&temporary, path).map_err(io("the machine identity could not be written"))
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
