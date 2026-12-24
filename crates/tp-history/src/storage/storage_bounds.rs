//! History database write-lease locking and WAL/page capacity enforcement.

use crate::{History, MAX_WAL_BYTES, Result};
use std::path::Path;

pub(crate) struct WriteLease(std::fs::File);

impl Drop for WriteLease {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

pub(crate) fn write_lease(cache: &Path) -> Result<WriteLease> {
    let file = lease_file(cache)?;
    fs2::FileExt::lock_exclusive(&file)?;
    Ok(WriteLease(file))
}

/// The publication lease, or `None` without waiting while another process holds it.
pub(crate) fn try_write_lease(cache: &Path) -> Result<Option<WriteLease>> {
    let file = lease_file(cache)?;
    match fs2::FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(Some(WriteLease(file))),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn lease_file(cache: &Path) -> Result<std::fs::File> {
    Ok(std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(cache.join("publication.lock"))?)
}

pub(crate) fn capacity(history: &History) -> Result<()> {
    checkpoint(history)?;
    let pages = history
        .conn
        .query_row("PRAGMA page_count", [], |r| r.get::<_, i64>(0))? as u64;
    loop {
        let free = history
            .conn
            .query_row("PRAGMA freelist_count", [], |r| r.get::<_, i64>(0))?
            as u64;
        if pages.saturating_sub(free) * 4096
            < history.max_database_bytes.saturating_sub(8 * 1024 * 1024)
        {
            break;
        }
        let deleted = history.conn.execute(
            "DELETE FROM changes WHERE rowid=(SELECT rowid FROM changes LIMIT 1)",
            [],
        )?;
        if deleted == 0 {
            return Err(coded!(HistoryResourceLimited, "database capacity reached").into());
        }
        checkpoint(history)?;
    }
    Ok(())
}

fn checkpoint(history: &History) -> Result<()> {
    let wal = history.cache.join("history.sqlite3-wal");
    if std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0) >= MAX_WAL_BYTES - 32 * 1024 * 1024 {
        let busy: i64 = history
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        if busy != 0 {
            return Err(coded!(HistoryResourceLimited, "WAL checkpoint is blocked").into());
        }
    }
    Ok(())
}
