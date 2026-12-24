use super::*;
use crate::results::{MAX_SET_BYTES, MAX_SETS, MAX_STORE_BYTES};

#[test]
fn sets_saved_within_one_second_leave_in_insertion_order() {
    let scratch = tp_test_support::scratch_dir();
    let store = ResultSetStore::open(scratch.path()).unwrap();
    let mut ids = Vec::new();
    for _ in 0..MAX_SETS + 60 {
        ids.push(store.save(set()).unwrap());
        // One shared creation time: the time of saving must not decide.
        store
            .conn
            .execute("UPDATE result_sets SET created=0", [])
            .unwrap();
    }
    assert_eq!(row_count(&store.conn), MAX_SETS as i64);
    for (index, id) in ids.iter().enumerate() {
        assert_eq!(store.load(id).is_ok(), index >= 60, "set {index}");
    }
}

#[test]
fn a_set_survives_a_hundred_other_small_searches() {
    let scratch = tp_test_support::scratch_dir();
    let store = ResultSetStore::open(scratch.path()).unwrap();
    let first = store.save(set()).unwrap();
    for _ in 0..100 {
        store.save(set()).unwrap();
    }
    assert_eq!(store.load(&first).unwrap().generation, 7);
}

#[test]
fn the_byte_bound_evicts_the_oldest_sets_first() {
    let scratch = tp_test_support::scratch_dir();
    let store = ResultSetStore::open(scratch.path()).unwrap();
    let fitting = MAX_STORE_BYTES / MAX_SET_BYTES;
    for index in 0..fitting + 3 {
        store
            .conn
            .execute(
                "INSERT INTO result_sets(id,created,expires,payload) VALUES(?1,0,9999999999,zeroblob(?2))",
                params![format!("{index:02}"), MAX_SET_BYTES as i64],
            )
            .unwrap();
    }
    let newest = store.save(set()).unwrap();
    assert!(store.load(&newest).is_ok());
    let kept: Vec<String> = store
        .conn
        .prepare("SELECT id FROM result_sets WHERE id<>?1 ORDER BY rowid")
        .unwrap()
        .query_map([&newest], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    // The newest set takes a few bytes, so one fewer of the full-size sets fits.
    let expected: Vec<String> = (4..fitting + 3)
        .map(|index| format!("{index:02}"))
        .collect();
    assert_eq!(kept, expected);
}
