use super::*;
use crate::store::Store;

fn indexed() -> (tempfile::TempDir, Store) {
    let directory = tp_test_support::scratch_dir();
    let root = directory.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
    std::fs::write(root.join("notes.md"), b"caf\xc3\xa9 \xff text\n").unwrap();
    let mut store = Store::open(&root, &directory.path().join("cache")).unwrap();
    store.index().unwrap();
    (directory, store)
}

/// Each region's stored key beside the key of its text.
fn stored_and_expected(conn: &Connection) -> Vec<[Option<Vec<u8>>; 2]> {
    let mut bodies = RegionBodies::new(conn).unwrap();
    let mut statement = conn
        .prepare("SELECT r.content_key,f.revision,r.start,r.end FROM regions r JOIN files f ON f.id=r.file_id")
        .unwrap();
    let mut rows = statement.query([]).unwrap();
    let mut keys = Vec::new();
    while let Some(row) = rows.next().unwrap() {
        let revision: String = row.get(1).unwrap();
        let text = bodies
            .read(&revision, row.get(2).unwrap(), row.get(3).unwrap())
            .unwrap();
        let expected = ContentKey::of(&text).as_bytes().to_vec();
        keys.push([row.get(0).unwrap(), Some(expected)]);
    }
    assert!(keys.len() >= 2);
    keys
}

fn all_stand(conn: &Connection) -> bool {
    stored_and_expected(conn)
        .iter()
        .all(|[stored, expected]| stored == expected)
}

#[test]
fn publication_stores_the_key_of_each_regions_text() {
    let (_directory, mut store) = indexed();
    assert!(all_stand(&store.conn));
    std::fs::write(store.root.join("a.rs"), "fn a() { b() }\nfn b() {}\n").unwrap();
    store.index().unwrap();
    assert!(all_stand(&store.conn));
}

#[test]
fn keys_are_read_without_source_text() {
    let (_directory, store) = indexed();
    let expected = ContentKey::of("anything");
    store.conn.execute("DELETE FROM contents", []).unwrap();
    let mut keys = RegionKeys::new(&store.conn).unwrap();
    let key = keys.key(Some(expected.as_bytes()), "absent", 0, 1).unwrap();
    assert_eq!(key, expected);
}

#[test]
fn another_contract_or_a_missing_key_falls_back_to_the_text() {
    let (_directory, store) = indexed();
    let revision: String = store
        .conn
        .query_row("SELECT revision FROM files WHERE path='a.rs'", [], |row| {
            row.get(0)
        })
        .unwrap();
    let wrong = ContentKey::of("wrong");
    let right = ContentKey::of("fn a() {}");
    let mut keys = RegionKeys::new(&store.conn).unwrap();
    assert_eq!(keys.key(None, &revision, 0, 9).unwrap(), right);
    store
        .conn
        .execute(
            "UPDATE meta SET value='older model' WHERE key=?1",
            [CONTRACT],
        )
        .unwrap();
    let mut keys = RegionKeys::new(&store.conn).unwrap();
    let key = keys.key(Some(wrong.as_bytes()), &revision, 0, 9).unwrap();
    assert_eq!(key, right);
}

#[test]
fn a_pass_over_an_unchanged_tree_refreshes_keys_of_another_contract() {
    let (_directory, mut store) = indexed();
    let generation = store.generation().unwrap();
    store
        .conn
        .execute_batch(
            "UPDATE regions SET content_key=NULL;
             UPDATE meta SET value='older model' WHERE key='region_key_contract';",
        )
        .unwrap();
    store.index().unwrap();
    assert!(all_stand(&store.conn));
    assert_eq!(store.generation().unwrap(), generation);
}
