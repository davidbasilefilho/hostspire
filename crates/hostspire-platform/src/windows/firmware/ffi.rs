//! The firmware table interface: copy the raw SMBIOS table the firmware gave Windows.
#![allow(unsafe_code)]

use windows_sys::Win32::System::SystemInformation::GetSystemFirmwareTable;

/// The `RSMB` provider signature: "RSMB" read as a big-endian number.
const RAW_SMBIOS: u32 = 0x5253_4D42;
/// Upper bound on a table; real ones are a few tens of kilobytes.
const MAX_BYTES: u32 = 4 * 1024 * 1024;

/// The raw SMBIOS data: a header, then the structure table.
pub(super) fn raw_smbios() -> Result<Vec<u8>, String> {
    // SAFETY: a null buffer of size zero asks only for the size that is needed.
    let needed = unsafe { GetSystemFirmwareTable(RAW_SMBIOS, 0, std::ptr::null_mut(), 0) };
    if needed == 0 || needed > MAX_BYTES {
        return Err("the firmware table is not available".to_owned());
    }
    let mut buffer = vec![0u8; needed as usize];
    // SAFETY: `buffer` is initialised, writable and exactly `needed` bytes long.
    let written =
        unsafe { GetSystemFirmwareTable(RAW_SMBIOS, 0, buffer.as_mut_ptr().cast(), needed) };
    if written == 0 || written > needed {
        return Err("the firmware table could not be read".to_owned());
    }
    buffer.truncate(written as usize);
    Ok(buffer)
}
