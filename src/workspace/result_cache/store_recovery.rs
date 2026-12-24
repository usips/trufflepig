//! The workspace result store is disposable: commits skip syncs, and a file that a
//! power loss damaged is replaced instead of failing every later search.
use anyhow::{Context, Result};
use rusqlite::{Connection, ErrorCode, config::DbConfig};
use std::{io::ErrorKind, path::Path};

pub(super) const STORE_NAME: &str = "workspace.sqlite3";

/// Each request opens and closes this store, and closing the last connection would
/// copy and sync the whole WAL. Result sets are disposable and expire in minutes,
/// so the 1,000-page automatic checkpoint is enough.
pub(crate) fn keep_wal_on_close(conn: &Connection) -> Result<()> {
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    Ok(())
}

/// Whether SQLite reported the store damaged or not a database.
pub(super) fn is_damaged(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code)
            .is_some_and(|code| {
                matches!(code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
            })
    })
}

/// Reads every row's key and expiry, which finds most damage without reading payloads.
pub(super) fn scan_rows(conn: &Connection) -> rusqlite::Result<()> {
    conn.query_row(
        "SELECT count(id),max(expires) FROM workspace_results NOT INDEXED",
        [],
        |_| Ok(()),
    )
}

/// Removes a damaged store with its WAL files; its result handles expire early.
pub(super) fn discard(cache: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let path = cache.join(format!("{STORE_NAME}{suffix}"));
        match std::fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(error).with_context(|| format!("remove {}", path.display()));
            }
            _ => {}
        }
    }
    Ok(())
}
