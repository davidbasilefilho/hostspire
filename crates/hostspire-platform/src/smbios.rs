//! Reads the SMBIOS table the firmware hands to the operating system: BIOS, board and memory
//! modules. The table is untrusted bytes; a damaged one yields what could be read and no panic.
//! Serial numbers and asset tags are never read.

/// One memory module slot that holds a module.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct MemoryDevice {
    /// Slot name printed on the board, such as `DIMM_A1`.
    pub slot: Option<String>,
    /// Capacity in bytes.
    pub size_bytes: Option<u64>,
    /// Manufacturer's part number.
    pub part_number: Option<String>,
    /// Speed the module is rated for, in mega-transfers per second.
    pub rated_mts: Option<u32>,
    /// Speed the module runs at, in mega-transfers per second.
    pub configured_mts: Option<u32>,
}

/// What the firmware reports about itself and the board.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Smbios {
    /// BIOS version string.
    pub bios_version: Option<String>,
    /// BIOS release date as the firmware writes it, usually `MM/DD/YYYY`.
    pub bios_date: Option<String>,
    /// Board manufacturer.
    pub board_vendor: Option<String>,
    /// Board model.
    pub board_model: Option<String>,
    /// Installed memory modules.
    pub memory: Vec<MemoryDevice>,
}

const MAX_STRUCTURES: usize = 4096;
const TYPE_BIOS: u8 = 0;
const TYPE_BOARD: u8 = 2;
const TYPE_MEMORY_DEVICE: u8 = 17;
const TYPE_END: u8 = 127;

/// Strings firmware vendors leave in place of real values.
fn is_placeholder(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower.contains("o.e.m")
        || lower.contains("not specified")
        || lower.contains("not available")
        || lower.contains("default string")
        || lower.contains("unknown")
        || lower == "none"
        || lower == "n/a"
}

/// One structure: its formatted bytes and its strings.
struct Structure<'a> {
    kind: u8,
    formatted: &'a [u8],
    strings: Vec<&'a [u8]>,
}

impl Structure<'_> {
    fn u8_at(&self, offset: usize) -> Option<u8> {
        self.formatted.get(offset).copied()
    }

    fn u16_at(&self, offset: usize) -> Option<u16> {
        let bytes = self.formatted.get(offset..offset.checked_add(2)?)?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32_at(&self, offset: usize) -> Option<u32> {
        let bytes = self.formatted.get(offset..offset.checked_add(4)?)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// The string whose 1-based index is stored at `offset`.
    fn string_at(&self, offset: usize) -> Option<String> {
        let index = usize::from(self.u8_at(offset)?);
        let raw = self.strings.get(index.checked_sub(1)?)?;
        let text = String::from_utf8_lossy(raw).trim().to_owned();
        (!is_placeholder(&text)).then_some(text)
    }
}

/// Splits the structure table. Stops at the end marker, at a structure that does not fit and
/// after a fixed number of structures.
fn structures(table: &[u8]) -> Vec<Structure<'_>> {
    let mut found = Vec::new();
    let mut position = 0usize;
    while found.len() < MAX_STRUCTURES {
        let Some(header) = table.get(position..position + 4) else {
            break;
        };
        let (kind, length) = (header[0], usize::from(header[1]));
        if length < 4 {
            break;
        }
        let Some(formatted) = table.get(position..position + length) else {
            break;
        };
        // Strings follow the formatted area and end with an empty string (two NUL bytes).
        let rest = &table[position + length..];
        let mut strings = Vec::new();
        let mut cursor = 0usize;
        let consumed = loop {
            let Some(tail) = rest.get(cursor..) else {
                break None;
            };
            let Some(end) = tail.iter().position(|byte| *byte == 0) else {
                break None;
            };
            if end == 0 {
                // An empty string ends the list; a structure without strings has two NULs.
                break Some(if cursor == 0 { 2 } else { cursor + 1 });
            }
            strings.push(&tail[..end]);
            cursor += end + 1;
        };
        found.push(Structure {
            kind,
            formatted,
            strings,
        });
        if kind == TYPE_END {
            break;
        }
        let Some(consumed) = consumed else { break };
        position += length + consumed;
    }
    found
}

fn memory_size(structure: &Structure<'_>) -> Option<u64> {
    let size = structure.u16_at(0x0C)?;
    match size {
        // No module in the slot, or the firmware does not know.
        0 | 0xFFFF => None,
        0x7FFF => {
            let megabytes = u64::from(structure.u32_at(0x1C)? & 0x7FFF_FFFF);
            (megabytes > 0).then(|| megabytes * 1024 * 1024)
        }
        _ if size & 0x8000 != 0 => Some(u64::from(size & 0x7FFF) * 1024),
        _ => Some(u64::from(size) * 1024 * 1024),
    }
}

/// A speed field: zero and all ones mean unknown, and all ones in the 16-bit field defers to
/// the 32-bit extended field.
fn speed(structure: &Structure<'_>, field: usize, extended: usize) -> Option<u32> {
    let value = structure.u16_at(field)?;
    let speed = match value {
        0 => return None,
        0xFFFF => structure.u32_at(extended)?,
        other => u32::from(other),
    };
    // No memory runs faster than this, so a larger number is a damaged table.
    (1..=100_000).contains(&speed).then_some(speed)
}

/// Reads a structure table: the bytes after the 8-byte header of the Windows firmware table.
pub(crate) fn parse_table(table: &[u8]) -> Smbios {
    let mut result = Smbios::default();
    for structure in structures(table) {
        match structure.kind {
            TYPE_BIOS => {
                result.bios_version = structure.string_at(0x05);
                result.bios_date = structure.string_at(0x08);
            }
            TYPE_BOARD => {
                result.board_vendor = structure.string_at(0x04);
                result.board_model = structure.string_at(0x05);
            }
            TYPE_MEMORY_DEVICE => {
                let Some(size_bytes) = memory_size(&structure) else {
                    continue;
                };
                result.memory.push(MemoryDevice {
                    slot: structure.string_at(0x10),
                    size_bytes: Some(size_bytes),
                    part_number: structure.string_at(0x1A),
                    rated_mts: speed(&structure, 0x15, 0x54),
                    configured_mts: speed(&structure, 0x20, 0x58),
                });
            }
            _ => {}
        }
    }
    result
}

/// Reads what Windows returns for the `RSMB` firmware table: eight header bytes, the length
/// of the table, then the table.
pub(crate) fn parse_windows(raw: &[u8]) -> Smbios {
    let Some(header) = raw.get(..8) else {
        return Smbios::default();
    };
    let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    let end = 8usize.saturating_add(length).min(raw.len());
    parse_table(&raw[8..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// One structure: `length` formatted bytes with the given fields, then the strings.
    fn structure(kind: u8, length: usize, fields: &[(usize, &[u8])], strings: &[&str]) -> Vec<u8> {
        let mut bytes = vec![0u8; length];
        bytes[0] = kind;
        bytes[1] = length as u8;
        for (offset, value) in fields {
            bytes[*offset..*offset + value.len()].copy_from_slice(value);
        }
        for text in strings {
            bytes.extend(text.as_bytes());
            bytes.push(0);
        }
        bytes.push(0);
        if strings.is_empty() {
            bytes.push(0);
        }
        bytes
    }

    fn memory(size: u16, extended: u32, strings: &[&str]) -> Vec<u8> {
        structure(
            TYPE_MEMORY_DEVICE,
            0x5C,
            &[
                (0x0C, &size.to_le_bytes()),
                (0x10, &[1]),
                (0x18, &[2]),
                (0x1A, &[3]),
                (0x15, &3200u16.to_le_bytes()),
                (0x20, &3000u16.to_le_bytes()),
                (0x1C, &extended.to_le_bytes()),
            ],
            strings,
        )
    }

    fn table() -> Vec<u8> {
        let mut table = structure(
            TYPE_BIOS,
            0x18,
            &[(0x04, &[1]), (0x05, &[2]), (0x08, &[3])],
            &["AMI", "1.20", "01/02/2025"],
        );
        table.extend(structure(
            TYPE_BOARD,
            0x10,
            &[(0x04, &[1]), (0x05, &[2]), (0x07, &[3])],
            &["Example Corp", "EX-100 Board", "BOARD-SERIAL-9"],
        ));
        // 16 GB module with a serial number and a placeholder part number.
        table.extend(memory(
            16384,
            0,
            &["DIMM_A1", "MEMORY-SERIAL-7", "To Be Filled By O.E.M."],
        ));
        // Empty slot.
        table.extend(memory(0, 0, &["DIMM_A2"]));
        // 64 GB module: the size field defers to the extended field.
        table.extend(memory(
            0x7FFF,
            65536,
            &["DIMM_B1", "SERIAL", "KF3200C16D4/64GX"],
        ));
        table.extend(structure(TYPE_END, 4, &[], &[]));
        table
    }

    #[test]
    fn reads_firmware_and_installed_modules_but_never_serial_numbers() {
        let parsed = parse_table(&table());
        assert_eq!(parsed.bios_version.as_deref(), Some("1.20"));
        assert_eq!(parsed.bios_date.as_deref(), Some("01/02/2025"));
        assert_eq!(parsed.board_vendor.as_deref(), Some("Example Corp"));
        assert_eq!(parsed.board_model.as_deref(), Some("EX-100 Board"));
        // The empty slot is skipped, the extended size is used and the placeholder is dropped.
        assert_eq!(parsed.memory.len(), 2);
        assert_eq!(parsed.memory[0].size_bytes, Some(16 << 30));
        assert_eq!(parsed.memory[0].part_number, None);
        assert_eq!(parsed.memory[0].rated_mts, Some(3200));
        assert_eq!(parsed.memory[0].configured_mts, Some(3000));
        assert_eq!(parsed.memory[1].size_bytes, Some(64 << 30));
        assert_eq!(
            parsed.memory[1].part_number.as_deref(),
            Some("KF3200C16D4/64GX")
        );
        let everything = format!("{parsed:?}");
        for serial in ["BOARD-SERIAL-9", "MEMORY-SERIAL-7", "SERIAL\""] {
            assert!(!everything.contains(serial), "{serial} leaked");
        }
    }

    #[test]
    fn a_table_cut_anywhere_yields_what_was_complete() {
        let table = table();
        for length in 0..table.len() {
            let parsed = parse_table(&table[..length]);
            assert!(parsed.memory.len() <= 2);
        }
    }

    proptest! {
        #[test]
        #[cfg_attr(miri, ignore)]
        fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..2048)) {
            let parsed = parse_table(&bytes);
            prop_assert!(parsed.memory.len() <= bytes.len() / 4);
            let _ = parse_windows(&bytes);
        }

        #[test]
        #[cfg_attr(miri, ignore)]
        fn a_damaged_valid_table_never_panics(position in 0usize..2000, value in any::<u8>()) {
            let mut table = table();
            let at = position % table.len();
            table[at] = value;
            let _ = parse_table(&table);
        }
    }
}
