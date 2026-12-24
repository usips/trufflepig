//! Byte-pair merging that counts the final parts: repeatedly join the leftmost
//! adjacent pair of lowest rank. Short pieces rescan a stack buffer; longer ones
//! use a heap, so a megabyte run of one character stays `O(n log n)`.

use super::vocabulary::rank;
use std::{cmp::Reverse, collections::BinaryHeap};

const SHORT_PIECE: usize = 128;
const UNMERGEABLE: u32 = u32::MAX;

/// Tokens in `piece`, which is not a token itself.
pub(super) fn merged_token_count(piece: &[u8]) -> usize {
    if piece.len() <= SHORT_PIECE {
        count_by_scan(piece)
    } else {
        count_by_heap(piece)
    }
}

fn pair_rank(piece: &[u8], start: usize, end: usize) -> u32 {
    rank(&piece[start..end]).unwrap_or(UNMERGEABLE)
}

pub(super) fn count_by_scan(piece: &[u8]) -> usize {
    // `starts[i]` begins part `i`; `ranks[i]` ranks parts `i` and `i + 1` joined.
    let mut starts = [0u8; SHORT_PIECE + 1];
    let mut ranks = [UNMERGEABLE; SHORT_PIECE + 1];
    let mut parts = piece.len();
    for (index, start) in starts[..=parts].iter_mut().enumerate() {
        *start = index as u8;
    }
    for (index, rank) in ranks.iter_mut().enumerate().take(parts.saturating_sub(1)) {
        *rank = pair_rank(piece, index, index + 2);
    }
    loop {
        let mut best = (UNMERGEABLE, 0);
        for (index, &rank) in ranks[..parts].iter().enumerate() {
            if rank < best.0 {
                best = (rank, index);
            }
        }
        let (lowest, index) = best;
        if lowest == UNMERGEABLE {
            return parts;
        }
        starts.copy_within(index + 2..=parts, index + 1);
        ranks.copy_within(index + 1..parts, index);
        parts -= 1;
        let joined = |first: usize| {
            if first + 2 <= parts {
                pair_rank(
                    piece,
                    usize::from(starts[first]),
                    usize::from(starts[first + 2]),
                )
            } else {
                UNMERGEABLE
            }
        };
        ranks[index] = joined(index);
        if index > 0 {
            ranks[index - 1] = joined(index - 1);
        }
    }
}

pub(super) fn count_by_heap(piece: &[u8]) -> usize {
    let length = piece.len();
    // Parts form a list over their start offsets; `ends[start]` begins the next part.
    let mut ends: Vec<usize> = (1..=length).collect();
    let mut previous: Vec<usize> = (0..length).map(|start| start.wrapping_sub(1)).collect();
    let mut ranks = vec![UNMERGEABLE; length];
    let mut heap = BinaryHeap::with_capacity(length);
    for (start, rank) in ranks.iter_mut().enumerate().take(length.saturating_sub(1)) {
        *rank = pair_rank(piece, start, start + 2);
        if *rank != UNMERGEABLE {
            heap.push(Reverse((*rank, start)));
        }
    }
    let mut parts = length;
    while let Some(Reverse((rank, start))) = heap.pop() {
        // A merge since the push changed or removed this pair.
        if ranks[start] != rank {
            continue;
        }
        let absorbed = ends[start];
        let end = ends[absorbed];
        ends[start] = end;
        ranks[absorbed] = UNMERGEABLE;
        parts -= 1;
        if end < length {
            previous[end] = start;
            ranks[start] = pair_rank(piece, start, ends[end]);
        } else {
            ranks[start] = UNMERGEABLE;
        }
        if ranks[start] != UNMERGEABLE {
            heap.push(Reverse((ranks[start], start)));
        }
        if start > 0 {
            let before = previous[start];
            ranks[before] = pair_rank(piece, before, end);
            if ranks[before] != UNMERGEABLE {
                heap.push(Reverse((ranks[before], before)));
            }
        }
    }
    parts
}
