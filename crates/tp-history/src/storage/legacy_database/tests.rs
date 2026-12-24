//! An older process may hold the old database open in any state while it is emptied.
use super::*;
use rusqlite::Connection;
use std::os::unix::fs::MetadataExt;

const OLD_SCHEMA: &str = "PRAGMA journal_mode=WAL;
    CREATE TABLE IF NOT EXISTS identity(common_dir TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS traversal(tip TEXT,depth INTEGER,oid TEXT,PRIMARY KEY(tip,depth));";

/// Opens the database as an older build does and stores a megabyte of paths.
fn old_process(cache: &Path) -> Connection {
    let conn = Connection::open(cache.join(LEGACY_DATABASE)).unwrap();
    conn.execute_batch(OLD_SCHEMA).unwrap();
    conn.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<9999)
         INSERT INTO traversal SELECT 'tip',i,hex(randomblob(40)) FROM n;",
    )
    .unwrap();
    conn
}

fn rows(conn: &Connection) -> i64 {
    conn.query_row("SELECT count(*) FROM traversal", [], |row| row.get(0))
        .unwrap()
}

fn size(cache: &Path) -> u64 {
    std::fs::metadata(cache.join(LEGACY_DATABASE))
        .unwrap()
        .len()
}

#[test]
fn an_idle_older_connection_survives_and_starts_over() {
    let cache = tp_test_support::scratch_dir();
    let old = old_process(cache.path());
    old.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    let inode = std::fs::metadata(cache.path().join(LEGACY_DATABASE))
        .unwrap()
        .ino();
    assert!(size(cache.path()) > EMPTY_BYTES);
    assert!(clear(cache.path(), false));
    assert!(size(cache.path()) <= EMPTY_BYTES);
    // Same file, so the older connection and any newcomer share one database.
    old.execute_batch(OLD_SCHEMA).unwrap();
    old.execute("INSERT INTO traversal VALUES('new',0,'oid')", [])
        .unwrap();
    let newcomer = Connection::open(cache.path().join(LEGACY_DATABASE)).unwrap();
    assert_eq!(rows(&newcomer), 1);
    let check: String = newcomer
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    let kept = std::fs::metadata(cache.path().join(LEGACY_DATABASE)).unwrap();
    assert_eq!(kept.ino(), inode);
}

#[test]
fn an_older_reader_keeps_its_snapshot_and_defers_the_reclaim() {
    let cache = tp_test_support::scratch_dir();
    let old = old_process(cache.path());
    old.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    old.execute_batch("BEGIN").unwrap();
    assert_eq!(rows(&old), 10_000);
    assert!(!clear(cache.path(), false));
    assert_eq!(rows(&old), 10_000);
    old.execute_batch("COMMIT").unwrap();
    assert!(clear(cache.path(), false));
    assert!(size(cache.path()) <= EMPTY_BYTES);
}

#[test]
fn an_older_writer_defers_the_reclaim_and_commits() {
    let cache = tp_test_support::scratch_dir();
    let old = old_process(cache.path());
    old.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    old.execute_batch("BEGIN IMMEDIATE; DELETE FROM traversal WHERE depth=0;")
        .unwrap();
    assert!(!clear(cache.path(), false));
    old.execute_batch("COMMIT").unwrap();
    assert_eq!(rows(&old), 9_999);
}

#[test]
fn a_cleared_database_may_regrow_within_its_bound() {
    let cache = tp_test_support::scratch_dir();
    assert!(clear(cache.path(), false), "a missing file needs no work");
    assert!(!cache.path().join(LEGACY_DATABASE).exists());
    drop(old_process(cache.path()));
    let grown = size(cache.path());
    assert!(clear(cache.path(), true));
    assert_eq!(size(cache.path()), grown);
}
