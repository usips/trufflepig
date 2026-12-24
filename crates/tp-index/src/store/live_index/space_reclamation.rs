//! Best-effort return of a publication's freed space
//! ([publication storage](../../../docs/index-storage-contract.md#publication-storage)).
use super::INDEX_NAME;
use crate::index_error::Result;
use crate::store::index_deadline;
use rusqlite::{Connection, config::DbConfig};
use std::{fs, path::Path, time::Duration};
use tp_runtime::query_deadline::QueryDeadline;

/// Smaller leftovers wait for the next publication.
const LEFTOVER_WAL_BYTES: u64 = 4 * 1024 * 1024;

/// Returns freed pages to the filesystem and truncates the WAL after a
/// publication. Best effort: a reader on an older snapshot leaves the WAL in
/// place, and the checkpoint never waits on its busy handler.
pub(in crate::store) fn reclaim_after_publish(
    conn: &Connection,
    deadline: Option<&QueryDeadline>,
) -> Result<()> {
    if deadline.is_some_and(QueryDeadline::expired) {
        return Ok(());
    }
    // Each step frees pages, so the statement runs to completion.
    let mut vacuum = conn.prepare("PRAGMA incremental_vacuum")?;
    let mut steps = vacuum.query([])?;
    while steps.next()?.is_some() {}
    drop(steps);
    drop(vacuum);
    truncate_wal(conn, deadline)
}

/// Writes back a WAL that a reader kept a publication from truncating; the
/// next pass that publishes nothing calls this. Never waits for a reader.
pub(in crate::store) fn reclaim_leftover_wal(
    conn: &Connection,
    cache: &Path,
    deadline: Option<&QueryDeadline>,
) -> Result<()> {
    let wal = cache.join(format!("{INDEX_NAME}-wal"));
    if fs::metadata(wal).map_or(0, |wal| wal.len()) < LEFTOVER_WAL_BYTES {
        return Ok(());
    }
    truncate_wal(conn, deadline)
}

/// Stops the last connection to close from writing the WAL back, which would
/// refuse every reader for as long as that takes.
pub(crate) fn keep_wal_on_close(conn: &Connection) -> rusqlite::Result<()> {
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    Ok(())
}

fn truncate_wal(conn: &Connection, deadline: Option<&QueryDeadline>) -> Result<()> {
    conn.busy_timeout(Duration::ZERO)?;
    let checkpoint = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        row.get::<_, i64>(0)
    });
    let busy = match deadline {
        Some(deadline) => deadline.cap(index_deadline::SQLITE_BUSY_TIMEOUT),
        None => index_deadline::SQLITE_DEFAULT_BUSY_TIMEOUT,
    };
    conn.busy_timeout(busy)?;
    checkpoint?;
    Ok(())
}
