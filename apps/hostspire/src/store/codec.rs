//! Variable-length integers and the reader that takes them apart, shared by every binary form the
//! database keeps. Everything stored this way is decoded only inside the store.

use super::StoreError;

pub(super) fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

pub(super) fn unzigzag(code: u64) -> i64 {
    ((code >> 1) as i64) ^ -((code & 1) as i64)
}

/// Appends an unsigned number in LEB128: seven bits a byte, so small numbers take one.
pub(super) fn put(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value & 0x7f) as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub(super) fn put_signed(out: &mut Vec<u8>, value: i64) {
    put(out, zigzag(value));
}

pub(super) fn put_text(out: &mut Vec<u8>, text: &str) {
    put(out, text.len() as u64);
    out.extend_from_slice(text.as_bytes());
}

/// Reads what the `put` functions wrote, refusing anything that does not fit: a truncated or altered
/// value is an error that names `what` was being read, never a panic or a huge allocation.
pub(super) struct Reader<'a> {
    bytes: &'a [u8],
    what: &'static str,
}

impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8], what: &'static str) -> Reader<'a> {
        Reader { bytes, what }
    }

    pub(super) fn fail(&self, why: &str) -> StoreError {
        StoreError::Corrupt(format!("{}: {why}", self.what))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub(super) fn take(&mut self, count: usize) -> Result<&'a [u8], StoreError> {
        if count > self.bytes.len() {
            return Err(self.fail("truncated"));
        }
        let (head, tail) = self.bytes.split_at(count);
        self.bytes = tail;
        Ok(head)
    }

    pub(super) fn byte(&mut self) -> Result<u8, StoreError> {
        match self.take(1)? {
            [byte] => Ok(*byte),
            _ => Err(self.fail("truncated")),
        }
    }

    pub(super) fn varint(&mut self) -> Result<u64, StoreError> {
        let mut value = 0u64;
        for shift in (0..70).step_by(7) {
            let byte = self.byte()?;
            let bits = u64::from(byte & 0x7f);
            if shift == 63 && bits > 1 {
                return Err(self.fail("number too large"));
            }
            value |= bits << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(self.fail("number too long"))
    }

    pub(super) fn signed(&mut self) -> Result<i64, StoreError> {
        Ok(unzigzag(self.varint()?))
    }

    /// A number of items that follow, each at least one byte, so it cannot exceed what is left.
    pub(super) fn count(&mut self) -> Result<usize, StoreError> {
        let count = usize::try_from(self.varint()?).map_err(|_| self.fail("count"))?;
        if count > self.bytes.len() {
            return Err(self.fail("count exceeds the data"));
        }
        Ok(count)
    }

    pub(super) fn text(&mut self) -> Result<String, StoreError> {
        let length = self.count()?;
        String::from_utf8(self.take(length)?.to_vec()).map_err(|_| self.fail("text"))
    }
}
