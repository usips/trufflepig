// Layout of the generated o200k_base tables. `build.rs` includes this file, so the
// writer and the reader share one hash and one slot encoding.

/// Mergeable `o200k_base` ranks, `0..TOKEN_COUNT`; special tokens are never counted.
pub const TOKEN_COUNT: u32 = 199_998;
/// Longest mergeable token in bytes.
pub const MAX_TOKEN_BYTES: usize = 128;
/// log2 of the hash slots; about 38 % full, so a miss reads one or two slots.
pub const SLOT_BITS: u32 = 19;
/// Low bits of a slot hold `rank + 1`; the rest hold a hash fingerprint.
pub const RANK_BITS: u32 = 18;
pub const RANK_MASK: u32 = (1 << RANK_BITS) - 1;

const _: () = assert!(TOKEN_COUNT < RANK_MASK);

/// Character classes the `o200k_base` split pattern distinguishes.
pub const OTHER: u8 = 0;
pub const UPPER: u8 = 1;
pub const LOWER: u8 = 2;
/// `\p{Lm}` and `\p{Lo}`, which both case groups of the pattern accept.
pub const CASELESS: u8 = 3;
pub const MARK: u8 = 4;
pub const NUMBER: u8 = 5;
pub const SPACE: u8 = 6;
/// `\r` and `\n`.
pub const NEWLINE: u8 = 7;

/// First slot and fingerprint bits for a token's bytes.
pub fn vocabulary_hash(bytes: &[u8]) -> (usize, u32) {
    const MULTIPLIER: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut hash = (bytes.len() as u64).wrapping_mul(MULTIPLIER);
    for chunk in bytes.chunks(8) {
        let mut word = [0u8; 8];
        word[..chunk.len()].copy_from_slice(chunk);
        hash = (hash.rotate_left(23) ^ u64::from_le_bytes(word)).wrapping_mul(MULTIPLIER);
        hash ^= hash >> 32;
    }
    hash = hash.wrapping_mul(MULTIPLIER);
    let slot = (hash >> (64 - SLOT_BITS)) as usize;
    let fingerprint = ((hash >> 24) as u32) << RANK_BITS;
    (slot, fingerprint)
}
