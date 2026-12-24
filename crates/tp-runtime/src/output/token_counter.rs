//! Exact `o200k_base` ordinary token counts from read-only tables in the binary.
//! The tables are file-backed pages that every process shares, so counting needs
//! no start-up work and no private heap. `build.rs` generates them; the tests
//! compare every count with `tiktoken-rs`.

mod byte_pair_merge;
mod piece_scanner;
#[cfg(test)]
mod tests;
mod vocabulary;
mod vocabulary_layout;

use piece_scanner::PieceScanner;
use vocabulary_layout::MAX_TOKEN_BYTES;

/// Counts the `o200k_base` ordinary tokens of `text`.
pub fn count_tokens(text: &str) -> usize {
    PieceScanner::new(text).map(piece_tokens).sum()
}

/// Whether `text` has at most `limit` tokens; stops at the first piece past it.
pub fn within_token_limit(text: &str, limit: usize) -> bool {
    // Every token spans 1 to `MAX_TOKEN_BYTES` bytes.
    if text.len() <= limit {
        return true;
    }
    if text.len().div_ceil(MAX_TOKEN_BYTES) > limit {
        return false;
    }
    let mut remaining = limit;
    PieceScanner::new(text).all(|piece| match remaining.checked_sub(piece_tokens(piece)) {
        Some(left) => {
            remaining = left;
            true
        }
        None => false,
    })
}

fn piece_tokens(piece: &str) -> usize {
    let piece = piece.as_bytes();
    if vocabulary::rank(piece).is_some() {
        1
    } else {
        byte_pair_merge::merged_token_count(piece)
    }
}
