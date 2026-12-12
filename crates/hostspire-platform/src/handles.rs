//! How many operating system handles this process holds, to prove that a source releases what it
//! opens.

use crate::os;

/// Number of handles (Windows) or file descriptors (Linux, macOS) this process holds open, or
/// `None` where the system does not say.
#[must_use]
pub fn open_handle_count() -> Option<usize> {
    os::open_handle_count()
}
