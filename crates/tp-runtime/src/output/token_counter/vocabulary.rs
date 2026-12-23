//! Token rank lookup in the generated open-addressing table.

use super::vocabulary_layout::{MAX_TOKEN_BYTES, RANK_MASK, SLOT_BITS, vocabulary_hash};

static TOKEN_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/o200k_token_bytes.bin"));
/// Little-endian `u32` offsets: token `rank` spans `ends[rank]..ends[rank + 1]`.
static TOKEN_ENDS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/o200k_token_ends.bin"));
static SLOTS: &[u8; 4 << SLOT_BITS] = include_bytes!(concat!(env!("OUT_DIR"), "/o200k_slots.bin"));

fn word(table: &[u8], index: usize) -> u32 {
    let at = index * 4;
    u32::from_le_bytes([table[at], table[at + 1], table[at + 2], table[at + 3]])
}

/// The merge rank of `bytes`, or `None` when they are not one token.
pub(super) fn rank(bytes: &[u8]) -> Option<u32> {
    if bytes.len() > MAX_TOKEN_BYTES {
        return None;
    }
    let (mut slot, fingerprint) = vocabulary_hash(bytes);
    loop {
        let entry = word(SLOTS, slot);
        if entry == 0 {
            return None;
        }
        if entry & !RANK_MASK == fingerprint {
            let rank = (entry & RANK_MASK) - 1;
            if token(rank) == bytes {
                return Some(rank);
            }
        }
        slot = (slot + 1) % (1 << SLOT_BITS);
    }
}

/// The bytes of one token.
pub(super) fn token(rank: u32) -> &'static [u8] {
    let start = word(TOKEN_ENDS, rank as usize) as usize;
    let end = word(TOKEN_ENDS, rank as usize + 1) as usize;
    &TOKEN_BYTES[start..end]
}
