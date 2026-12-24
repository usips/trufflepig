//! A pass replaces the damaged rows that queries reported.
use super::*;

/// Damaged rows are answered around, reported by that query, and replaced by
/// the next pass although no file changed.
#[test]
fn a_query_that_meets_damage_has_the_next_pass_repair_it() {
    for column in ["facts", "contents"] {
        TEST_PASS_START_SKEW_NS.set(60_000_000_000);
        let (_directory, mut store) = indexed();
        let intact = stored(&store, column, "caller.rs");
        let expected = refs(&store);
        assert_eq!(expected.hits.len(), 2);
        assert!(!take_republish_request(&store.cache), "nothing to repair");

        damage(&store, column, "caller.rs");
        let answered = refs(&store);
        assert_eq!(hits(&answered), hits(&expected), "{column}");
        assert!(!answered.truncated, "{column}");
        assert!(
            take_republish_request(&store.cache),
            "{column}: the daemon is asked for a pass"
        );

        let generation = store.generation().unwrap();
        store.index().unwrap();
        assert_eq!(store.generation().unwrap(), generation + 1);
        assert_eq!(stored(&store, column, "caller.rs"), intact, "{column}");
        assert_eq!(hits(&refs(&store)), hits(&expected), "{column}");
        assert!(
            !take_republish_request(&store.cache),
            "{column}: the repaired row is read as stored"
        );
        store.index().unwrap();
        assert_eq!(
            store.generation().unwrap(),
            generation + 1,
            "{column}: one repair is enough"
        );
        TEST_PASS_START_SKEW_NS.set(0);
    }
}

/// The record of damage outlives a pass that fails or dies, and asks the daemon
/// only once however often the row is read.
#[test]
fn a_repair_survives_failed_and_killed_passes() {
    let (_directory, mut store) = indexed();
    let intact = stored(&store, "contents", "caller.rs");
    damage(&store, "contents", "caller.rs");
    refs(&store);
    assert!(take_republish_request(&store.cache));
    for _ in 0..3 {
        let failed = store.index_with_resolver(|_| Err(IndexError::msg("disk full")));
        assert!(failed.is_err());
        refs(&store);
        assert!(
            !take_republish_request(&store.cache),
            "a failing repair is retried at the normal pace"
        );
    }
    let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = store.index_with_resolver(|_| panic!("killed during the pass"));
    }));
    assert!(killed.is_err());
    assert_ne!(stored(&store, "contents", "caller.rs"), intact);
    store.index().unwrap();
    assert_eq!(stored(&store, "contents", "caller.rs"), intact);

    // Damage met while a pass runs is left for the next one.
    damage(&store, "contents", "caller.rs");
    refs(&store);
    let revision: String = store
        .conn
        .query_row(
            "SELECT revision FROM files WHERE path='target.rs'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    damage(&store, "contents", "target.rs");
    let reader = Connection::open(store.cache.join(live_index::INDEX_NAME)).unwrap();
    store
        .index_with_resolver(|staged| {
            republish_request::report_damage(&reader, &revision);
            resolve_all(staged)
        })
        .unwrap();
    assert!(take_republish_request(&store.cache));
    let generation = store.generation().unwrap();
    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), generation + 1);
    assert_ne!(stored(&store, "contents", "target.rs"), [1, 0]);
}
