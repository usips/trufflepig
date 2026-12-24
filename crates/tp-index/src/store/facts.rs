//! The `extraction_cache.facts` encoding: one file's [`Extraction`] as a
//! versioned, checksummed blob that readers query without decoding it whole
//! ([facts encoding](../../docs/index-storage-contract.md#facts-encoding)).
//! It holds no index-local ids. Blobs are untrusted: every read is checked,
//! and a [`FactsError`] means the file must be extracted again.
mod encode;
mod group;
mod owned;
mod rows;
#[cfg(test)]
mod tests;
mod view;
mod wire;

pub(crate) use encode::encode_extraction;
pub(crate) use rows::{FactDefinition, FactOccurrence, FactOccurrences};
pub(crate) use view::FactsView;

use tp_extract::Extraction;

/// First byte of every blob, and part of the extraction cache version, so a
/// bump on any change to the encoding extracts every file again.
pub(super) const FORMAT: u8 = 1;
const CHECKSUM_BYTES: usize = 8;
const HEADER_BYTES: usize = 1 + CHECKSUM_BYTES;
/// Candidate definitions kept per occurrence.
pub(crate) const MAX_CANDIDATES: usize = 64;

const HAS_TARGET: u64 = 1;
const HAS_CANDIDATES: u64 = 1 << 1;
/// The span's length differs from the name's.
const HAS_LENGTH: u64 = 1 << 2;
const FLAG_BITS: u32 = 3;
/// Provenance code of a payload kept in the string table.
const DYNAMIC_PROVENANCE: u8 = u8::MAX;

/// Why a stored facts blob cannot be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum FactsError {
    #[error("stored facts use unsupported encoding {0}")]
    Format(u8),
    #[error("stored facts fail their checksum")]
    Checksum,
    #[error("stored facts are truncated")]
    Truncated,
    #[error("stored facts are malformed: {0}")]
    Malformed(&'static str),
}

pub(crate) fn decode_extraction(facts: &[u8]) -> Result<Extraction, FactsError> {
    FactsView::parse(facts)?.to_extraction()
}

fn checksum(payload: &[u8]) -> [u8; CHECKSUM_BYTES] {
    let [b0, b1, b2, b3, b4, b5, b6, b7, ..] = *blake3::hash(payload).as_bytes();
    [b0, b1, b2, b3, b4, b5, b6, b7]
}
