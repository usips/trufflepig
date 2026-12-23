//! Reclaims the database of builds that stored one full path per tip.
//!
//! The file is emptied through SQLite and never unlinked. SQLite finds the `-wal`
//! and `-shm` files by path, so a process still using an unlinked database would
//! share them with whichever process recreates it, and could corrupt that one.
//! Emptying keeps one inode under SQLite's own locks: an older process sees an
//! empty database and creates its tables again.
use crate::Result;
use rusqlite::{Connection, OpenFlags, config::DbConfig};
use std::{path::Path, time::Duration};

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
    small(keep) || (empty(&path).is_ok() && small(EMPTY_BYTES))
}

fn empty(path: &Path) -> Result<()> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    conn.busy_timeout(Duration::ZERO)?;
    // Reading first makes the connection notice WAL mode. A reset that does not know
    // it rewrites the file directly and needs every other connection closed.
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_RESET_DATABASE, true)?;
    conn.execute_batch("VACUUM")?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_RESET_DATABASE, false)?;
    // A reader on an older snapshot keeps the pages until its connection closes.
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(())
}

#[cfg(test)]
mod tests;
