//! A corrupt index is quarantined and rebuilt, never repaired in place.
use super::*;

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
    let conn = raw(&cache);
    let page_size = pragma(&conn, "page_size");
    let root_page: i64 = conn
        .query_row(
            "SELECT rootpage FROM sqlite_master WHERE name='extraction_cache'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    drop(conn);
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
