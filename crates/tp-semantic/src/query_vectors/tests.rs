use super::*;
use crate::{DIMENSIONS, content_key};

fn vector(axis: usize) -> Embedding {
    let mut values = vec![0.0; DIMENSIONS];
    values[axis % DIMENSIONS] = 1.0;
    Embedding::from_values(&values).unwrap()
}

fn count(directory: &Path) -> i64 {
    Connection::open(directory.join(DATABASE))
        .unwrap()
        .query_row("SELECT count(*) FROM vectors", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn the_least_recently_used_query_is_dropped_beyond_the_bound() {
    let cache = tp_test_support::scratch_dir();
    let directory = cache.path();
    let shared = vector(0);
    let keys: Vec<_> = (0..MAX_QUERIES + 1)
        .map(|index| content_key(&format!("query {index}")))
        .collect();
    let fill = |range: std::ops::Range<usize>| {
        let entries = keys[range]
            .iter()
            .map(|key| (ContentKey::parse(key).unwrap(), &shared));
        put_all(&mut open_writer(directory).unwrap(), entries).unwrap();
    };
    fill(0..MAX_QUERIES as usize);
    // Reading the oldest entry makes the second oldest the next to go.
    assert!(get(directory, &keys[0]).unwrap().is_some());
    fill(MAX_QUERIES as usize..keys.len());
    assert_eq!(count(directory), MAX_QUERIES);
    assert!(get(directory, &keys[0]).unwrap().is_some());
    assert!(get(directory, &keys[1]).unwrap().is_none());
}

#[test]
fn a_locked_query_cache_answers_at_once() {
    let cache = tp_test_support::scratch_dir();
    let key = content_key("query");
    put(cache.path(), &key, &vector(0)).unwrap();
    let writer = open_writer(cache.path()).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(get(cache.path(), &key).unwrap().is_some());
    let error = put(cache.path(), &content_key("other"), &vector(1)).unwrap_err();
    assert!(error.is_sqlite_busy());
}

#[test]
fn a_damaged_query_cache_is_replaced() {
    let cache = tp_test_support::scratch_dir();
    fs::write(cache.path().join(DATABASE), vec![0x5A; 40_000]).unwrap();
    let key = content_key("query");
    assert!(get(cache.path(), &key).is_err());
    put(cache.path(), &key, &vector(0)).unwrap();
    assert!(get(cache.path(), &key).unwrap().is_some());
}
