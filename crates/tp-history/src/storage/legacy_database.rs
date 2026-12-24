//! Reclaims the database of builds that stored one full path per tip.
//!
//! The file is emptied in place, never unlinked ([`empty_in_place`]): an older process
//! sees an empty database and creates its tables again.
use std::path::Path;
use tp_runtime::sqlite_file::empty_in_place;

pub(crate) const LEGACY_DATABASE: &str = "history.sqlite3";
/// An older process may fill the file again; above this size it is emptied again.
const REGROWTH_BYTES: u64 = 16 * 1024 * 1024;
/// An empty database is at most this large.
const EMPTY_BYTES: u64 = 64 * 1024;

/// Empties the old database unless `cleared` earlier and still small, and returns
/// whether nothing is left to reclaim. Call it holding the publication lease, which
/// keeps older writers out; a connection in use defers it to a later open.
pub(super) fn clear(cache: &Path, cleared: bool) -> bool {
    let path = cache.join(LEGACY_DATABASE);
    let keep = if cleared { REGROWTH_BYTES } else { EMPTY_BYTES };
    let small = |keep| std::fs::metadata(&path).map_or(true, |file| file.len() <= keep);
    small(keep) || (empty_in_place(&path).is_ok() && small(EMPTY_BYTES))
}

#[cfg(test)]
mod tests;
