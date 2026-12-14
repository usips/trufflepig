//! Validated object identifiers, original-byte spans, and immutable result addresses.

mod git_oid;
pub use git_oid::{ContentRevision, GitOid, GitOidHex};

use crate::coded_error::CodedContext;
use crate::kernel_error::{KernelError, Result};
use serde::{Deserialize, Serialize};
use std::{fmt, num::NonZeroU32, ops::Range, str::FromStr};

/// Half-open offsets in original bytes; validate against the acquired buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
pub struct ByteSpan {
    pub start: u32,
    pub end: u32,
}

const _: () = assert!(size_of::<ByteSpan>() == 8);

impl ByteSpan {
    pub fn new(start: usize, end: usize) -> Result<Self> {
        if start > end {
            return Err(coded!(InvalidSpan, "reversed byte range").into());
        }
        let start = u32::try_from(start)
            .with_coded_context(|| coded!(InvalidSpan, "byte span exceeds u32 range"))?;
        let end = u32::try_from(end)
            .with_coded_context(|| coded!(InvalidSpan, "byte span exceeds u32 range"))?;
        Ok(Self { start, end })
    }

    pub fn start_usize(self) -> usize {
        self.start as usize
    }

    pub fn end_usize(self) -> usize {
        self.end as usize
    }

    pub fn range(self) -> Range<usize> {
        self.start as usize..self.end as usize
    }

    pub fn validate(self, length: usize) -> Result<Self> {
        if self.start > self.end || (self.end as usize) > length {
            return Err(coded!(InvalidSpan, "coordinates outside verified source").into());
        }
        Ok(self)
    }
}

/// Immutable 12-hex-character (48-bit) result-set identifier.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct ResultSetId([u8; 6]);

const _: () = assert!(size_of::<ResultSetId>() == 6);

impl ResultSetId {
    /// Canonical lowercase hex length of a serialized result-set ID.
    pub const HEX_LEN: usize = 12;
    /// All-zero identifier for unit-test fixtures.
    pub const ZERO: Self = Self([0; 6]);

    /// Generates a random 48-bit identifier.
    pub fn generate() -> Self {
        let bytes = uuid::Uuid::new_v4();
        let mut id = [0u8; 6];
        id.copy_from_slice(&bytes.as_bytes()[..6]);
        Self(id)
    }

    /// Parses 12 ASCII hex characters (case-insensitive) into a result-set ID.
    pub fn parse(value: &str) -> Result<Self> {
        if value.len() != Self::HEX_LEN {
            return Err(coded!(
                InvalidHandle,
                "invalid result-set ID; expected {} hex characters",
                Self::HEX_LEN
            )
            .into());
        }
        let mut bytes = [0u8; 6];
        let (pairs, _) = value.as_bytes().as_chunks::<2>();
        for (slot, pair) in bytes.iter_mut().zip(pairs) {
            let high = hex_nibble(pair[0])?;
            let low = hex_nibble(pair[1])?;
            *slot = (high << 4) | low;
        }
        Ok(Self(bytes))
    }
}

fn hex_nibble(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(coded!(
            InvalidHandle,
            "invalid result-set ID; expected {} hex characters",
            ResultSetId::HEX_LEN
        )
        .into()),
    }
}

impl fmt::Display for ResultSetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl FromStr for ResultSetId {
    type Err = KernelError;

    fn from_str(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResultHandle {
    pub set: ResultSetId,
    pub ordinal: NonZeroU32,
}

const _: () = assert!(size_of::<ResultHandle>() == 12);
const _: () = assert!(size_of::<Option<ResultHandle>>() == 12);

impl ResultHandle {
    pub fn ordinal_usize(self) -> usize {
        self.ordinal.get() as usize
    }
}

impl FromStr for ResultHandle {
    type Err = KernelError;

    fn from_str(value: &str) -> Result<Self> {
        let (set, ordinal) = value
            .rsplit_once(':')
            .with_coded_context(|| coded!(InvalidHandle, "expected SET:ORDINAL"))?;
        let set = ResultSetId::parse(set)?;
        let raw = ordinal
            .parse::<u32>()
            .with_coded_context(|| coded!(InvalidHandle, "invalid ordinal"))?;
        let ordinal = NonZeroU32::new(raw)
            .with_coded_context(|| coded!(InvalidHandle, "ordinal must be positive"))?;
        Ok(Self { set, ordinal })
    }
}

impl fmt::Display for ResultHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.set, self.ordinal)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResultCursor {
    pub set: ResultSetId,
    pub offset: u32,
}

const _: () = assert!(size_of::<ResultCursor>() == 12);

impl ResultCursor {
    pub fn offset_usize(self) -> usize {
        self.offset as usize
    }
}

impl FromStr for ResultCursor {
    type Err = KernelError;

    fn from_str(value: &str) -> Result<Self> {
        if value.starts_with("read:path:") {
            return Err(coded!(
                InvalidCursor,
                "path cursors resume with `show` using the same cursor; `more` takes SET@OFFSET"
            )
            .into());
        }
        if value.starts_with("read:") {
            return Err(coded!(
                InvalidCursor,
                "source cursors resume with `show` using the same cursor; `more` takes SET@OFFSET"
            )
            .into());
        }
        let (set, offset) = value
            .rsplit_once('@')
            .with_coded_context(|| coded!(InvalidCursor, "expected SET@OFFSET"))?;
        Ok(Self {
            set: ResultSetId::parse(set)
                .with_coded_context(|| coded!(InvalidCursor, "invalid result-set ID"))?,
            offset: offset
                .parse()
                .with_coded_context(|| coded!(InvalidCursor, "invalid offset"))?,
        })
    }
}

impl fmt::Display for ResultCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.set, self.offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validated_identifiers_and_addresses() {
        for size in [40, 64] {
            let oid = GitOid::parse(&"A".repeat(size)).unwrap();
            assert_eq!(oid.to_hex().as_str(), "a".repeat(size));
            assert_eq!(
                serde_json::from_str::<GitOid>(&serde_json::to_string(&oid).unwrap()).unwrap(),
                oid
            );
        }
        let rev = ContentRevision::of(b"source");
        assert_eq!(
            serde_json::from_str::<ContentRevision>(&serde_json::to_string(&rev).unwrap()).unwrap(),
            rev
        );
        assert!(GitOid::parse("deadbeef").is_err());
        assert!(GitOid::parse(&"z".repeat(40)).is_err());
        let id = ResultSetId::generate().to_string();
        assert_eq!(id.len(), ResultSetId::HEX_LEN);
        assert!(ResultSetId::parse(&"a".repeat(32)).is_err());
        assert!(format!("{id}:0").parse::<ResultHandle>().is_err());
        assert_eq!(
            format!("{id}:1")
                .parse::<ResultHandle>()
                .unwrap()
                .to_string(),
            format!("{id}:1")
        );
        assert_eq!(
            format!("{id}@5")
                .parse::<ResultCursor>()
                .unwrap()
                .to_string(),
            format!("{id}@5")
        );
        assert!(ByteSpan::new(2, 1).is_err());
        assert!(ByteSpan::new(0, 3).unwrap().validate(2).is_err());
    }

    #[test]
    fn git_oid_order_matches_lowercase_hex_across_sha1_and_sha256() {
        let hexes = [
            "00".repeat(20),
            "00".repeat(32),
            "01".repeat(20),
            "01".repeat(32),
            "0a".repeat(20),
            "0f".repeat(32),
            "ff".repeat(20),
            "ff".repeat(32),
        ];
        let oids: Vec<GitOid> = hexes
            .iter()
            .map(|hex| GitOid::parse(hex).unwrap())
            .collect();
        for (i, a) in oids.iter().enumerate() {
            for (j, b) in oids.iter().enumerate() {
                assert_eq!(a.cmp(b), hexes[i].cmp(&hexes[j]), "{a} vs {b}");
            }
        }
        // Deserialize handles both borrowed JSON strings and owned serde_json::Value.
        let value = serde_json::json!(hexes[3]);
        assert_eq!(serde_json::from_value::<GitOid>(value).unwrap(), oids[3]);
        let rev = ContentRevision::of(b"zero-copy");
        assert_eq!(
            serde_json::from_value::<ContentRevision>(serde_json::json!(rev.to_string())).unwrap(),
            rev
        );
    }
}
