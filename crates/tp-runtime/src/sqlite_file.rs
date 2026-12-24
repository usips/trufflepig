//! Creates and reclaims SQLite databases that other connections may have open.
use rusqlite::{Connection, OpenFlags, config::DbConfig};
use std::{
    fs::OpenOptions, io::ErrorKind, os::unix::fs::OpenOptionsExt, path::Path, time::Duration,
};

/// Creates an empty file only this user can read, for SQLite to open. An existing
/// file is left alone and never opened: closing any descriptor of a file drops every
/// POSIX lock this process holds on it, SQLite's included.
pub fn create_private(path: &Path) -> std::io::Result<()> {
    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path);
    match created {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

/// Empties the database at `path` through SQLite, keeping the file.
///
/// Unlinking would be unsafe: SQLite finds the `-wal` and `-shm` files by path, so a
/// process still using an unlinked database shares them with whichever process
/// recreates it and can corrupt that one. Emptying keeps one inode under SQLite's own
/// locks; other processes see an empty database. Fails as busy while one of them writes.
pub fn empty_in_place(path: &Path) -> rusqlite::Result<()> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    conn.busy_timeout(Duration::ZERO)?;
    // Reading first makes the connection notice WAL mode. A reset that does not know
    // it rewrites the file directly and needs every other connection closed. A damaged
    // file fails the read and can still be reset.
    let _ = conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()));
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_RESET_DATABASE, true)?;
    conn.execute_batch("VACUUM")?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_RESET_DATABASE, false)?;
    // A reader on an older snapshot keeps the pages until its connection closes.
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
}
