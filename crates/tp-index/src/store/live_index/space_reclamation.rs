//! Best-effort return of a publication's freed space
//! ([publication storage](../../../docs/index-storage-contract.md#publication-storage)).
use crate::index_error::Result;
use crate::store::index_deadline;
use rusqlite::Connection;
use std::time::Duration;
use tp_runtime::query_deadline::QueryDeadline;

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
