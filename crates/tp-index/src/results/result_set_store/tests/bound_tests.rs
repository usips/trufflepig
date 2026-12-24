use super::*;

/// `count` hits with random-looking names that neither intern nor compress well.
fn distinct_hits(count: usize, name_bytes: usize) -> Vec<ResultEntry> {
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    (0..count)
        .map(|index| {
            let name: String = (0..name_bytes)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    char::from(b'!' + (state % 90) as u8)
                })
                .collect();
            let hit = crate::results::Hit::new("a.rs", index, index + 1, 1, 1, name, "call");
            ResultEntry::LiveSource(hit)
        })
        .collect()
}

#[test]
fn large_sets_never_evict_another_query() {
    let scratch = tp_test_support::scratch_dir();
    let store = ResultSetStore::open(scratch.path()).unwrap();
    let other = store.save(set()).unwrap();
    for _ in 0..20 {
        let mut large = set();
        large.hits = distinct_hits(4_000, 700);
        store.save(large).unwrap();
    }
    assert_eq!(store.load(&other).unwrap().generation, 7);
    assert_eq!(row_count(&store.conn), 21);
}

#[test]
fn a_set_over_the_hit_limit_reports_the_exact_omission() {
    let scratch = tp_test_support::scratch_dir();
    let store = ResultSetStore::open(scratch.path()).unwrap();
    let mut large = set();
    large.hits = distinct_hits(MAX_HITS + 3, 4);
    // A collapsed `refs` row stands for every site it merged.
    let Some(ResultEntry::LiveSource(last)) = large.hits.last_mut() else {
        panic!("expected a live hit");
    };
    last.set_repeats(Some(5));

    let id = store.save(large).unwrap();
    let loaded = store.load(&id).unwrap();

    assert_eq!(loaded.hits.len(), MAX_HITS);
    assert!(loaded.truncated);
    assert_eq!(crate::results::omitted_hits(&loaded.coverage), 7);
}

#[test]
fn a_set_over_the_byte_limit_keeps_a_prefix_and_counts_the_rest() {
    let scratch = tp_test_support::scratch_dir();
    let store = ResultSetStore::open(scratch.path()).unwrap();
    let mut large = set();
    large.hits = distinct_hits(3_000, 2_000);

    let id = store.save(large).unwrap();
    let loaded = store.load(&id).unwrap();

    let kept = loaded.hits.len();
    assert!((500..3_000).contains(&kept), "kept {kept}");
    assert!(loaded.truncated);
    assert_eq!(
        crate::results::omitted_hits(&loaded.coverage),
        3_000 - kept as u64
    );
    let bytes: i64 = store
        .conn
        .query_row("SELECT length(payload) FROM result_sets", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(bytes <= crate::results::MAX_SET_BYTES as i64);
}
