//! Compact binary Git object IDs (33 B enum, free `Option` niche) and
//! zero-copy BLAKE3 content revisions (32 B).

use crate::coded_error::CodedContext;
use anyhow::{Result, bail};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{cmp::Ordering, fmt, ops::Deref, str::FromStr};

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// Full SHA-1 or SHA-256 Git object ID; abbreviated IDs are not identities.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum GitOid {
    Sha1([u8; 20]),
    Sha256([u8; 32]),
}

const _: () = assert!(size_of::<GitOid>() == 33);
const _: () = assert!(size_of::<Option<GitOid>>() == 33);

/// Stack-allocated lowercase ASCII hex rendering of a [`GitOid`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitOidHex {
    buf: [u8; 64],
    len: u8,
}

impl GitOidHex {
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len as usize]).expect("ASCII hex bytes")
    }
}

impl Deref for GitOidHex {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for GitOidHex {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for GitOidHex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl GitOid {
    pub fn parse(value: &str) -> Result<Self> {
        match value.len() {
            40 => {
                let mut bytes = [0u8; 20];
                decode_hex_into(value.as_bytes(), &mut bytes)?;
                Ok(Self::Sha1(bytes))
            }
            64 => {
                let mut bytes = [0u8; 32];
                decode_hex_into(value.as_bytes(), &mut bytes)?;
                Ok(Self::Sha256(bytes))
            }
            _ => bail!(coded!(
                InvalidOid,
                "expected full SHA-1 or SHA-256 object ID"
            )),
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Sha1(bytes) => bytes,
            Self::Sha256(bytes) => bytes,
        }
    }

    pub fn hex_len(&self) -> usize {
        self.as_bytes().len() * 2
    }

    /// Encodes lowercase ASCII hex on the stack with zero heap allocation.
    pub fn to_hex(&self) -> GitOidHex {
        let bytes = self.as_bytes();
        let mut buf = [0u8; 64];
        for (index, &byte) in bytes.iter().enumerate() {
            buf[index * 2] = HEX_LOWER[(byte >> 4) as usize];
            buf[index * 2 + 1] = HEX_LOWER[(byte & 0x0f) as usize];
        }
        GitOidHex {
            buf,
            len: (bytes.len() * 2) as u8,
        }
    }
}

impl Ord for GitOid {
    fn cmp(&self, other: &Self) -> Ordering {
        // Lexicographic byte order matches lowercase ASCII hex order even across lengths.
        self.as_bytes().cmp(other.as_bytes())
    }
}

impl PartialOrd for GitOid {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for GitOid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.to_hex().as_str())
    }
}

impl FromStr for GitOid {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

impl Serialize for GitOid {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.to_hex().as_str())
    }
}

impl<'de> Deserialize<'de> for GitOid {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct GitOidVisitor;
        impl de::Visitor<'_> for GitOidVisitor {
            type Value = GitOid;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a full SHA-1 or SHA-256 hexadecimal Git object ID")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> std::result::Result<GitOid, E> {
                GitOid::parse(value).map_err(de::Error::custom)
            }
        }
        deserializer.deserialize_str(GitOidVisitor)
    }
}

fn decode_hex_into(hex: &[u8], out: &mut [u8]) -> Result<()> {
    let (pairs, _) = hex.as_chunks::<2>();
    for (slot, pair) in out.iter_mut().zip(pairs) {
        let high = hex_nibble(pair[0])?;
        let low = hex_nibble(pair[1])?;
        *slot = (high << 4) | low;
    }
    Ok(())
}

fn hex_nibble(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => bail!(coded!(
            InvalidOid,
            "expected full SHA-1 or SHA-256 object ID"
        )),
    }
}

/// BLAKE3 identity of the complete original source buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct ContentRevision([u8; 32]);

const _: () = assert!(size_of::<ContentRevision>() == 32);

impl ContentRevision {
    pub fn of(bytes: &[u8]) -> Self {
        Self(*blake3::hash(bytes).as_bytes())
    }

    pub fn parse(value: &str) -> Result<Self> {
        let hash = blake3::Hash::from_hex(value)
            .with_coded_context(|| coded!(InvalidRevision, "expected BLAKE3 digest"))?;
        Ok(Self(*hash.as_bytes()))
    }
}

impl TryFrom<String> for ContentRevision {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl From<ContentRevision> for String {
    fn from(value: ContentRevision) -> Self {
        blake3::Hash::from_bytes(value.0).to_hex().to_string()
    }
}

impl fmt::Display for ContentRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(blake3::Hash::from_bytes(self.0).to_hex().as_str())
    }
}

impl Serialize for ContentRevision {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(blake3::Hash::from_bytes(self.0).to_hex().as_str())
    }
}

impl<'de> Deserialize<'de> for ContentRevision {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ContentRevisionVisitor;
        impl de::Visitor<'_> for ContentRevisionVisitor {
            type Value = ContentRevision;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a 64-character BLAKE3 hexadecimal digest")
            }

            fn visit_str<E: de::Error>(
                self,
                value: &str,
            ) -> std::result::Result<ContentRevision, E> {
                ContentRevision::parse(value).map_err(de::Error::custom)
            }
        }
        deserializer.deserialize_str(ContentRevisionVisitor)
    }
}
