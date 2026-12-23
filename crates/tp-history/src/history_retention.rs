//! Removes the history cache of a repository that was deleted.
use crate::{HISTORY_DATABASE, Result, history_worker, storage};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};

/// Removes `cache` when `deleted` holds for the Git common directory it records, and
/// returns that directory. A running worker or writer defers removal. `deleted`
/// answers again under the leases, so a repository restored meanwhile stays.
pub fn remove_deleted_repository(
    cache: &Path,
    deleted: impl Fn(&Path) -> bool,
) -> Result<Option<PathBuf>> {
    let Some(common_dir) = recorded_common_dir(cache) else {
        return Ok(None);
    };
    if !deleted(&common_dir) {
        return Ok(None);
    }
    let Some(_workers) = history_worker::try_exclude_workers(cache)? else {
        return Ok(None);
    };
    let Some(_writer) = storage::try_write_lease(cache)? else {
        return Ok(None);
    };
    if !deleted(&common_dir) {
        return Ok(None);
    }
    std::fs::remove_dir_all(cache)?;
    Ok(Some(common_dir))
}

/// The common directory the cache serves; `None` when no database names one.
fn recorded_common_dir(cache: &Path) -> Option<PathBuf> {
    [HISTORY_DATABASE, storage::LEGACY_DATABASE]
        .into_iter()
        .find_map(|name| {
            let conn = Connection::open_with_flags(
                cache.join(name),
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .ok()?;
            conn.busy_timeout(std::time::Duration::from_secs(1)).ok()?;
            let encoded: String = conn
                .query_row("SELECT common_dir FROM identity", [], |row| row.get(0))
                .ok()?;
            tp_kernel::path_codec::decode_path(&encoded).ok()
        })
}

#[cfg(test)]
mod tests;
