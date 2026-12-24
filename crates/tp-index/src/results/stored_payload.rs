//! Encoding and size bounds shared by both result databases. A set is
//! zstd-compressed JSON of at most [`MAX_SET_BYTES`]. A database keeps its newest
//! sets, up to [`MAX_SETS`] and [`MAX_STORE_BYTES`].

use super::{MAX_BYTES, ResultEntry};
use crate::index_error::Result;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tp_kernel::coded_error::CodedContext;

/// Most compressed bytes one set may occupy.
pub const MAX_SET_BYTES: usize = 2 * 1024 * 1024;
/// Sets one result database retains; the oldest leave first.
pub const MAX_SETS: usize = 200;
/// Most compressed bytes the retained sets of one database occupy together.
pub const MAX_STORE_BYTES: usize = 64 * 1024 * 1024;
/// Coverage key `{count, narrow_with}`: exactly how many matched hits (`refs`
/// sites) the set left out, and the query words that would admit them.
pub const OMITTED_HITS_KEY: &str = "omitted_hits";

const NARROWING_WORDS: &str = "file:PREFIX, lang:LANG or kind:KIND";
const COMPRESSION_LEVEL: i32 = 1;

/// The statement that evicts the oldest sets of `table` past both bounds. Row ids
/// give the insertion order: timestamps tie for every set saved in one second.
pub fn eviction_sql(table: &str) -> String {
    format!(
        "DELETE FROM {table} WHERE rowid IN (
            SELECT rowid FROM (
                SELECT rowid,count(*) OVER newest AS sets,sum(length(payload)) OVER newest AS bytes
                FROM {table}
                WINDOW newest AS (ORDER BY rowid DESC ROWS UNBOUNDED PRECEDING))
            WHERE sets>{MAX_SETS} OR bytes>{MAX_STORE_BYTES})"
    )
}

/// Encodes `build(keep)` for the largest `keep <= hits` found to fit the bounds,
/// shrinking in proportion to the overflow. Returns the payload and `keep`.
pub fn encode_bounded<T: Serialize>(
    hits: usize,
    mut build: impl FnMut(usize) -> Result<T>,
) -> Result<(Vec<u8>, usize)> {
    let mut keep = hits;
    loop {
        let plain = serde_json::to_vec(&build(keep)?)?;
        let (size, bound) = if plain.len() > MAX_BYTES {
            (plain.len(), MAX_BYTES)
        } else {
            let packed = zstd::bulk::compress(&plain, COMPRESSION_LEVEL)?;
            if packed.len() <= MAX_SET_BYTES {
                return Ok((packed, keep));
            }
            (packed.len(), MAX_SET_BYTES)
        };
        if keep == 0 {
            return Err(coded!(ResultCacheUnavailable, "metadata exceeds cache capacity").into());
        }
        keep = (keep * bound / size).min(keep - 1);
    }
}

/// Decodes a stored payload; a damaged one is `result_unavailable`.
pub fn decode<T: DeserializeOwned>(payload: &[u8]) -> Result<T> {
    let invalid = || {
        coded!(
            ResultUnavailable,
            "stored result format is invalid; search again"
        )
    };
    let plain = zstd::stream::decode_all(payload).with_coded_context(invalid)?;
    Ok(serde_json::from_slice(&plain).with_coded_context(invalid)?)
}

/// Matched hits a coverage object records as left out.
pub fn omitted_hits(coverage: &Value) -> u64 {
    coverage[OMITTED_HITS_KEY]["count"].as_u64().unwrap_or(0)
}

/// Adds `count` omitted hits to a coverage object.
pub fn record_omitted_hits(coverage: &mut Value, count: usize) {
    if count > 0 {
        let count = omitted_hits(coverage).saturating_add(count as u64);
        coverage[OMITTED_HITS_KEY] = json!({"count": count, "narrow_with": NARROWING_WORDS});
    }
}

/// `N hits omitted, narrow with file:PREFIX, lang:LANG or kind:KIND`.
pub fn omitted_hits_summary(coverage: &Value) -> Option<String> {
    let count = omitted_hits(coverage);
    let plural = if count == 1 { "" } else { "s" };
    (count > 0).then(|| format!("{count} hit{plural} omitted, narrow with {NARROWING_WORDS}"))
}

/// Matches one entry stands for: the sites a `refs` row collapsed, else one.
pub fn matched_hits(entry: &ResultEntry) -> usize {
    match entry {
        ResultEntry::LiveSource(hit) => hit.repeats_usize().unwrap_or(1),
        ResultEntry::Commit(_) | ResultEntry::Change(_) => 1,
    }
}
