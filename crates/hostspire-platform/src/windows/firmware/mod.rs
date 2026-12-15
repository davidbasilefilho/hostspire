//! BIOS, board and memory modules from the firmware's SMBIOS table.

mod ffi;

use crate::smbios::{Smbios, parse_windows};

/// Reads and parses the table.
pub(crate) fn smbios() -> Result<Smbios, String> {
    ffi::raw_smbios().map(|raw| parse_windows(&raw))
}
