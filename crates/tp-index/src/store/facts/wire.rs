//! Bounds-checked varint primitives of the facts encoding. Every read returns
//! a [`FactsError`] instead of panicking, because stored blobs are untrusted.
use super::FactsError;

type Result<T> = std::result::Result<T, FactsError>;

/// Longest varint of a 64-bit value.
const MAX_VARINT_BYTES: usize = 10;

pub(super) fn put(output: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        output.push(value as u8 | 0x80);
        value >>= 7;
    }
    output.push(value as u8);
}

/// Appends `value` as a zigzag difference from `previous`, then remembers it.
pub(super) fn put_delta(output: &mut Vec<u8>, previous: &mut u32, value: u32) {
    let delta = i64::from(value) - i64::from(*previous);
    put(output, ((delta << 1) ^ (delta >> 63)) as u64);
    *previous = value;
}

/// The unread rest of one encoded section.
#[derive(Clone, Copy)]
pub(super) struct WireReader<'a>(&'a [u8]);

impl<'a> WireReader<'a> {
    pub(super) const fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    pub(super) const fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    /// An upper bound on the items left, since each takes at least one byte.
    pub(super) fn bounded_capacity(self, count: u32) -> usize {
        (count as usize).min(self.0.len())
    }

    pub(super) fn byte(&mut self) -> Result<u8> {
        let (&first, rest) = self.0.split_first().ok_or(FactsError::Truncated)?;
        self.0 = rest;
        Ok(first)
    }

    pub(super) fn varint(&mut self) -> Result<u64> {
        let mut value = 0_u64;
        for position in 0..MAX_VARINT_BYTES {
            let byte = self.byte()?;
            let bits = u64::from(byte & 0x7f);
            let shift = 7 * position as u32;
            if (bits << shift) >> shift != bits {
                return Err(FactsError::Malformed("integer overflow"));
            }
            value |= bits << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(FactsError::Malformed("integer overflow"))
    }

    pub(super) fn number(&mut self) -> Result<u32> {
        u32::try_from(self.varint()?).map_err(|_| FactsError::Malformed("integer overflow"))
    }

    /// Reads a zigzag difference from `previous`, then remembers the value.
    pub(super) fn delta(&mut self, previous: &mut u32) -> Result<u32> {
        let encoded = self.varint()?;
        let delta = (encoded >> 1) as i64 ^ -((encoded & 1) as i64);
        *previous = i64::from(*previous)
            .checked_add(delta)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or(FactsError::Malformed("offset out of range"))?;
        Ok(*previous)
    }

    pub(super) fn take(&mut self, length: u32) -> Result<&'a [u8]> {
        let (taken, rest) = self
            .0
            .split_at_checked(length as usize)
            .ok_or(FactsError::Truncated)?;
        self.0 = rest;
        Ok(taken)
    }

    /// Fails unless the section was read to its end.
    pub(super) const fn finish(self) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(FactsError::Malformed("trailing bytes"))
        }
    }
}
