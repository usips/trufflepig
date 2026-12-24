use super::*;
use crate::store::{Store, is_index_warming};
use rusqlite::OpenFlags;
use std::time::Duration;
use tp_kernel::coded_error::ErrorChain;

fn indexed_fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let directory = tp_test_support::scratch_dir();
    let root = directory.path().join("root");
    let cache = directory.path().join("cache");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("lib.rs"), "pub fn alpha() {}\n").unwrap();
    Store::open(&root, &cache).unwrap().index().unwrap();
    (directory, root, cache)
}

fn raw(cache: &Path) -> Connection {
    Connection::open(cache.join(INDEX_NAME)).unwrap()
}

fn pragma(conn: &Connection, name: &str) -> i64 {
    conn.pragma_query_value(None, name, |row| row.get(0))
        .unwrap()
}

#[test]
fn new_index_is_stamped_and_incrementally_vacuumed() {
    let (_directory, _root, cache) = indexed_fixture();
    let conn = raw(&cache);
    assert_eq!(pragma(&conn, "user_version"), schema::INDEX_SCHEMA_REVISION);
    assert_eq!(pragma(&conn, "auto_vacuum"), AUTO_VACUUM_INCREMENTAL);
    assert_eq!(pragma(&conn, "freelist_count"), 0);
    assert_eq!(
        std::fs::metadata(cache.join(format!("{INDEX_NAME}-wal")))
            .map_or(0, |metadata| metadata.len()),
        0,
        "publication truncates the WAL when no reader holds it"
    );
}

#[test]
fn mismatched_schema_revision_reads_as_warming_then_rebuilds() {
    let (_directory, root, cache) = indexed_fixture();
    {
        let conn = raw(&cache);
        conn.execute_batch("CREATE TABLE result_sets(id INTEGER PRIMARY KEY);")
            .unwrap();
        conn.pragma_update(None, "user_version", schema::INDEX_SCHEMA_REVISION + 1)
            .unwrap();
    }
    let read = Store::open_read(&root, &cache, QueryDeadline::after(Duration::from_secs(5)));
    assert!(is_index_warming(&read.err().unwrap()));

    let mut store = Store::open(&root, &cache).unwrap();
    assert_eq!(store.generation().unwrap(), 0);
    assert_eq!(
        pragma(&store.conn, "user_version"),
        schema::INDEX_SCHEMA_REVISION
    );
    assert_eq!(pragma(&store.conn, "auto_vacuum"), AUTO_VACUUM_INCREMENTAL);
    let stale: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name='result_sets'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stale, 0);
    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), 1);
    Store::open_read(&root, &cache, QueryDeadline::after(Duration::from_secs(5))).unwrap();
}

/// Another revision may use names of this one's tables for views.
#[test]
fn views_of_another_revision_do_not_block_the_rebuild() {
    for older_build_dropped_tables in [false, true] {
        let (_directory, root, cache) = indexed_fixture();
        {
            let conn = raw(&cache);
            conn.execute_batch(
                "PRAGMA foreign_keys=OFF;
                 ALTER TABLE names RENAME TO name_rows;
                 CREATE VIEW names AS SELECT * FROM name_rows;
                 CREATE VIEW newer AS SELECT name FROM names;",
            )
            .unwrap();
            let revision = if older_build_dropped_tables {
                for name in [true, false]
                    .into_iter()
                    .flat_map(|virtual_only| table_names(&conn, virtual_only).unwrap())
                {
                    conn.execute_batch(&format!("DROP TABLE IF EXISTS {name};"))
                        .unwrap();
                }
                0
            } else {
                schema::INDEX_SCHEMA_REVISION + 1
            };
            conn.pragma_update(None, "user_version", revision).unwrap();
        }
        let mut store = Store::open(&root, &cache).unwrap();
        store.index().unwrap();
        assert_eq!(store.generation().unwrap(), 1);
        Store::open_read(&root, &cache, QueryDeadline::after(Duration::from_secs(5))).unwrap();
    }
}

#[test]
fn mismatched_schema_revision_waits_for_a_free_writer_lease() {
    let (_directory, root, cache) = indexed_fixture();
    raw(&cache)
        .pragma_update(None, "user_version", schema::INDEX_SCHEMA_REVISION + 1)
        .unwrap();
    let lease = std::fs::File::open(cache.join("index.lock")).unwrap();
    fs2::FileExt::lock_exclusive(&lease).unwrap();

    let error = Store::open(&root, &cache).err().unwrap();
    assert!(is_index_warming(&error), "{}", ErrorChain(&error));
    let generation: String = raw(&cache)
        .query_row("SELECT value FROM meta WHERE key='generation'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(generation, "1");
}

#[test]
fn unstamped_legacy_index_is_discarded() {
    let directory = tp_test_support::scratch_dir();
    let root = directory.path().join("root");
    let cache = directory.path().join("cache");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    raw(&cache)
        .execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
             INSERT INTO meta VALUES('generation','7');
             CREATE TABLE files(path TEXT, id INTEGER PRIMARY KEY);
             CREATE VIRTUAL TABLE documents USING fts5(body);",
        )
        .unwrap();
    let store = Store::open(&root, &cache).unwrap();
    assert_eq!(store.generation().unwrap(), 0);
    let columns: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('files')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(columns, 13);
}

#[test]
fn corrupt_index_is_quarantined_and_rebuilt() {
    let (_directory, root, cache) = indexed_fixture();
    std::fs::write(cache.join(INDEX_NAME), vec![0x5a; 8192]).unwrap();
    let _ = std::fs::remove_file(cache.join(format!("{INDEX_NAME}-wal")));
    let _ = std::fs::remove_file(cache.join(format!("{INDEX_NAME}-shm")));

    let mut store = Store::open(&root, &cache).unwrap();
    assert_eq!(store.generation().unwrap(), 0);
    assert_eq!(
        std::fs::read(cache.join(QUARANTINE_NAME)).unwrap(),
        vec![0x5a; 8192]
    );
    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), 1);
}

/// Creation never syncs, so a power loss can keep any subset of its writes.
#[test]
fn an_index_damaged_before_its_first_publication_is_rebuilt() {
    // Everything after the header page, the tail of the file, or every page.
    let losses: [fn(&mut Vec<u8>); 3] = [
        |file| file[4_096..].fill(0),
        |file| file.truncate(4_096),
        |file| file.fill(0),
    ];
    for (case, lose) in losses.into_iter().enumerate() {
        let directory = tp_test_support::scratch_dir();
        let root = directory.path().join("root");
        let cache = directory.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("lib.rs"), "pub fn alpha() {}\n").unwrap();
        drop(Store::open(&root, &cache).unwrap());
        let path = cache.join(INDEX_NAME);
        let mut file = std::fs::read(&path).unwrap();
        lose(&mut file);
        std::fs::write(&path, file).unwrap();
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(cache.join(format!("{INDEX_NAME}{suffix}")));
        }

        let mut store = Store::open(&root, &cache).unwrap();
        store.index().unwrap();
        assert_eq!(store.generation().unwrap(), 1, "case {case}");
        assert_eq!(store.coverage().unwrap().total_files, 1, "case {case}");
    }
}

#[test]
fn corrupt_index_is_left_alone_while_another_writer_holds_the_lease() {
    let (_directory, root, cache) = indexed_fixture();
    std::fs::write(cache.join(INDEX_NAME), vec![0x5a; 8192]).unwrap();
    let _ = std::fs::remove_file(cache.join(format!("{INDEX_NAME}-wal")));
    let _ = std::fs::remove_file(cache.join(format!("{INDEX_NAME}-shm")));
    let lease = std::fs::File::open(cache.join("index.lock")).unwrap();
    fs2::FileExt::lock_exclusive(&lease).unwrap();

    let error = Store::open(&root, &cache).err().unwrap();
    assert!(is_index_corrupt(&error), "{}", ErrorChain(&error));
    assert!(!cache.join(QUARANTINE_NAME).exists());
}

#[test]
fn corruption_found_by_an_unbounded_pass_is_quarantined_for_the_next_pass() {
    let (_directory, root, cache) = indexed_fixture();
    let (page_size, root_page): (i64, i64) = {
        let conn = raw(&cache);
        (
            pragma(&conn, "page_size"),
            conn.query_row(
                "SELECT rootpage FROM sqlite_master WHERE name='extraction_cache'",
                [],
                |row| row.get(0),
            )
            .unwrap(),
        )
    };
    let mut store = Store::open(&root, &cache).unwrap();
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(cache.join(INDEX_NAME))
            .unwrap();
        file.seek(SeekFrom::Start(((root_page - 1) * page_size) as u64))
            .unwrap();
        file.write_all(&vec![0xff; page_size as usize]).unwrap();
    }
    // An edit makes the pass consult the damaged extraction cache.
    std::fs::write(root.join("lib.rs"), "pub fn beta() {}\n").unwrap();

    let error = store.index().unwrap_err();
    assert!(is_index_corrupt(&error), "{}", ErrorChain(&error));
    assert!(cache.join(QUARANTINE_NAME).exists());
    assert_eq!(store.generation().unwrap(), 0);
    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), 1);
}

#[test]
fn a_current_index_opens_while_another_connection_holds_the_write_lock() {
    let (_directory, root, cache) = indexed_fixture();
    let publisher = raw(&cache);
    publisher
        .execute_batch("BEGIN IMMEDIATE; UPDATE meta SET value='2' WHERE key='generation';")
        .unwrap();

    let deadline = QueryDeadline::after(Duration::from_secs(1));
    let store = Store::open_for_reconcile(&root, &cache, deadline).unwrap();
    assert_eq!(
        store.generation().unwrap(),
        1,
        "readers see the last commit"
    );
    assert_eq!(pragma(&store.conn, "foreign_keys"), 1);
    publisher.execute_batch("COMMIT;").unwrap();
    assert_eq!(store.generation().unwrap(), 2);
}

/// A reader on an older snapshot keeps the publication's WAL; closing the
/// writer must not write it back while later readers wait.
#[test]
fn closing_the_last_writer_leaves_a_kept_wal_to_the_next_pass() {
    let (_directory, root, cache) = indexed_fixture();
    let wal =
        || std::fs::metadata(cache.join(format!("{INDEX_NAME}-wal"))).map_or(0, |wal| wal.len());
    let mut store = Store::open(&root, &cache).unwrap();
    let reader = raw(&cache);
    reader
        .execute_batch("PRAGMA query_only=ON; BEGIN; SELECT count(*) FROM files;")
        .unwrap();
    for file in 0..60 {
        let body = format!("pub fn filler_{file}() {{}}\n").repeat(1500);
        std::fs::write(root.join(format!("filler{file}.rs")), body).unwrap();
    }
    store.index().unwrap();
    let kept = wal();
    assert!(kept > 4 * 1024 * 1024, "the reader keeps the WAL: {kept}");
    let read_only = OpenFlags::SQLITE_OPEN_READ_ONLY;
    drop(reader);
    drop(store);
    assert_eq!(wal(), kept, "closing wrote nothing back");
    let late = Connection::open_with_flags(cache.join(INDEX_NAME), read_only).unwrap();
    late.busy_timeout(Duration::ZERO).unwrap();
    let files: i64 = late
        .query_row("SELECT count(*) FROM files", [], |row| row.get(0))
        .unwrap();
    assert_eq!(files, 61, "the kept WAL is readable");
    drop(late);

    let mut store = Store::open(&root, &cache).unwrap();
    let generation = store.generation().unwrap();
    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), generation);
    assert_eq!(wal(), 0, "a pass without changes writes it back");
}
