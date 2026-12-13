//! Reads the product name and version from the version resource Windows returns for an
//! executable. The block is untrusted bytes; reading never goes past its end.

use crate::executable::ExecutableInfo;

/// Longest value kept, in UTF-16 units.
const MAX_VALUE: usize = 128;

fn units(block: &[u8]) -> impl Iterator<Item = u16> + '_ {
    block
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
}

/// The value of a `StringFileInfo` entry: the key as UTF-16, a terminator, padding to a four byte
/// boundary, then the value.
fn value(block: &[u8], key: &str) -> Option<String> {
    let needle: Vec<u8> = key
        .encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut offset = 0;
    while offset + needle.len() <= block.len() {
        let at = block[offset..]
            .windows(needle.len())
            .position(|window| window == needle.as_slice())?
            + offset;
        // A key is stored at an even offset, right after the six-byte header of its entry.
        if at % 2 == 0 {
            let after = (at + needle.len()).next_multiple_of(4);
            let text: Vec<u16> = units(block.get(after..)?)
                .take_while(|unit| *unit != 0)
                .take(MAX_VALUE)
                .collect();
            let text: String = String::from_utf16_lossy(&text)
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            let text = text.trim().to_owned();
            if !text.is_empty() {
                return Some(text);
            }
        }
        offset = at + 2;
    }
    None
}

/// Extracts what the block says.
pub(crate) fn parse(block: &[u8]) -> ExecutableInfo {
    ExecutableInfo {
        product_name: value(block, "ProductName"),
        version: value(block, "ProductVersion").or_else(|| value(block, "FileVersion")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// An entry as in a version resource: a six-byte header, the key and the value, each
    /// terminated and padded to four bytes.
    fn entry(key: &str, value: &str) -> Vec<u8> {
        let mut bytes = vec![0u8; 6];
        bytes.extend(key.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        bytes.extend(value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        bytes
    }

    #[test]
    fn product_name_and_version_are_read_and_the_file_version_is_the_fallback() {
        let mut block = vec![0u8; 40];
        block.extend(entry("CompanyName", "Example Studio"));
        block.extend(entry("FileVersion", "1.2.3.4"));
        block.extend(entry("ProductName", "Example Game"));
        let info = parse(&block);
        assert_eq!(info.product_name.as_deref(), Some("Example Game"));
        assert_eq!(info.version.as_deref(), Some("1.2.3.4"));
        block.extend(entry("ProductVersion", "2.0"));
        assert_eq!(parse(&block).version.as_deref(), Some("2.0"));
    }

    proptest! {
        #[test]
        #[cfg_attr(miri, ignore)]
        fn a_damaged_block_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..1500)) {
            let info = parse(&bytes);
            prop_assert!(info.product_name.is_none_or(|name| name.chars().count() <= MAX_VALUE));
        }
    }
}
