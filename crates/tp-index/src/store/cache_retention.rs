//! What the router sweep needs to retire caches: when a cache was last used,
//! and removal of an index whose schema revision this build cannot read
//! ([cache sweep](../../docs/runtime-contract.md#cache-and-daemon)).
use super::{live_index, schema, writer_lease};
use crate::index_error::Result;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

/// Its modification time records the cache's last use; the file stays empty.
const CACHE_USE_MARKER: &str = "last-used";
/// Uses within this window of the recorded one are not recorded again.
const CACHE_USE_RESOLUTION: Duration = Duration::from_secs(60 * 60);
/// Removed last to first, so an interrupted removal leaves an openable database.
const INDEX_FILES: [&str; 3] = ["index.sqlite3-shm", "index.sqlite3-wal", "index.sqlite3"];

/// Notes that a store opened `cache`. Best effort: a read-only cache stays usable.
pub(super) fn record_cache_use(cache: &Path) {
    let now = SystemTime::now();
    let recent = modified(&cache.join(CACHE_USE_MARKER))
        .and_then(|used| now.duration_since(used).ok())
        .is_some_and(|age| age < CACHE_USE_RESOLUTION);
    if !recent {
        set_last_cache_use(cache, now);
    }
}

fn set_last_cache_use(cache: &Path, used: SystemTime) {
    let _ = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.join(CACHE_USE_MARKER))
        .and_then(|marker| marker.set_modified(used));
}

/// When `cache` was last used. A cache without the marker answers with its newest
/// index, root marker, or diagnostics write; `None` when it has none of them.
pub fn last_cache_use(cache: &Path) -> Option<SystemTime> {
    modified(&cache.join(CACHE_USE_MARKER)).or_else(|| {
        let events = fs::read_dir(cache.join("diagnostics"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("events-"))
            .filter_map(|entry| modified(&entry.path()));
        [
            live_index::INDEX_NAME,
            "cache-root",
            "diagnostics/sessions.sqlite3",
        ]
        .into_iter()
        .filter_map(|name| modified(&cache.join(name)))
        .chain(events)
        .max()
    })
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

/// Removes an index of an older schema revision, which the next writer would only
/// empty, and keeps the cache's embeddings and diagnostics. Call it holding the
/// daemon lease; false when the index is current, newer, unreadable, or being written.
pub fn remove_obsolete_index(cache: &Path) -> Result<bool> {
    if !has_obsolete_index(cache)? {
        return Ok(false);
    }
    let Some(_lease) = writer_lease::try_writer_lease(cache)? else {
        return Ok(false);
    };
    // The revision may have changed before the lease was taken.
    if !has_obsolete_index(cache)? {
        return Ok(false);
    }
    let used = last_cache_use(cache);
    for name in INDEX_FILES {
        live_index::remove_if_present(&cache.join(name))?;
    }
    if let Some(used) = used {
        set_last_cache_use(cache, used);
    }
    Ok(true)
}

/// Whether the index names a root and carries an older schema revision.
pub fn has_obsolete_index(cache: &Path) -> Result<bool> {
    let index = cache.join(live_index::INDEX_NAME);
    if !index.is_file() {
        return Ok(false);
    }
    let conn = Connection::open_with_flags(
        &index,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(1))?;
    if live_index::stored_revision(&conn)? >= schema::INDEX_SCHEMA_REVISION {
        return Ok(false);
    }
    Ok(conn
        .query_row("SELECT 1 FROM meta WHERE key='root'", [], |_| Ok(()))
        .optional()?
        .is_some())
}
