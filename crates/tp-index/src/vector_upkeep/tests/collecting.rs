//! A vector may go only while every root of the repository can say what it uses.
use super::*;

/// Collects often enough to delete anything that ever looked unused.
fn collect_for_days(checkouts: &Checkouts) -> Vec<VectorUpkeep> {
    (1..=4).map(|day| checkouts.upkeep(day * DAY)).collect()
}

/// Asserts that no pass deleted or even recorded a vector, each naming `caches`.
fn assert_deferred(checkouts: &Checkouts, reason: &str, caches: &[PathBuf]) {
    for report in collect_for_days(checkouts) {
        assert!(report.collected.is_empty(), "{reason}: {report:?}");
        let mut named: Vec<_> = report.deferred.iter().map(|defer| &defer.cache).collect();
        named.sort_unstable();
        let mut caches: Vec<_> = caches.iter().collect();
        caches.sort_unstable();
        assert_eq!(named, caches, "{reason}: {report:?}");
    }
    assert!(checkouts.has("fn shared() {}\n"), "{reason}");
    assert_eq!(checkouts.recorded_unused(), 0, "{reason}");
}

fn remove_index(cache: &Path) {
    for name in ["index.sqlite3", "index.sqlite3-wal", "index.sqlite3-shm"] {
        let _ = fs::remove_file(cache.join(name));
    }
}

type MakeIncomplete = fn(&Checkouts, &str);

/// Every way an index can be unable to tell what its root uses.
fn incomplete_states() -> Vec<(&'static str, MakeIncomplete)> {
    vec![
        ("removed as obsolete", |checkouts, name| {
            remove_index(&checkouts.cache(name));
        }),
        ("created and not yet published", |checkouts, name| {
            let cache = checkouts.cache(name);
            remove_index(&cache);
            drop(Store::open(&checkouts.root(name), &cache).unwrap());
        }),
        ("an empty file", |checkouts, name| {
            let cache = checkouts.cache(name);
            remove_index(&cache);
            fs::write(cache.join("index.sqlite3"), b"").unwrap();
        }),
        ("of an older schema", |checkouts, name| {
            Connection::open(checkouts.cache(name).join("index.sqlite3"))
                .unwrap()
                .pragma_update(None, "user_version", 1)
                .unwrap();
        }),
        ("published without files", |checkouts, name| {
            let conn = Connection::open(checkouts.cache(name).join("index.sqlite3")).unwrap();
            conn.execute_batch(
                "UPDATE meta SET value=json_set(value,'$.indexed_files',0) WHERE key='coverage'",
            )
            .unwrap();
        }),
        ("from a scan that missed a directory", |checkouts, name| {
            let conn = Connection::open(checkouts.cache(name).join("index.sqlite3")).unwrap();
            conn.execute_batch(
                "UPDATE meta SET value=json_set(value,'$.walk_failures',1) WHERE key='coverage'",
            )
            .unwrap();
        }),
        (
            "missing the key and the bytes of a region",
            |checkouts, name| {
                Connection::open(checkouts.cache(name).join("index.sqlite3"))
                    .unwrap()
                    .execute_batch("DELETE FROM contents; UPDATE regions SET content_key=NULL;")
                    .unwrap();
            },
        ),
        ("not a database", |checkouts, name| {
            let cache = checkouts.cache(name);
            remove_index(&cache);
            fs::write(cache.join("index.sqlite3"), vec![0x5A; 40_000]).unwrap();
        }),
    ]
}

#[test]
fn nothing_looks_unused_while_every_index_is_rebuilt() {
    for (state, make_incomplete) in incomplete_states() {
        let checkouts = Checkouts::new();
        checkouts.index("main");
        checkouts.index("lane");
        checkouts.prepare("main");
        for name in ["main", "lane"] {
            make_incomplete(&checkouts, name);
        }
        let caches = [checkouts.cache("main"), checkouts.cache("lane")];
        assert_deferred(&checkouts, state, &caches);
    }
}

#[test]
fn one_incomplete_worktree_protects_what_only_it_uses() {
    for (state, make_incomplete) in incomplete_states() {
        let checkouts = Checkouts::new();
        checkouts.index("main");
        checkouts.index("lane");
        checkouts.prepare("main");
        // Main moves on; only the worktree still has the shared source.
        checkouts.write("main", "shared.rs", "fn changed() {}\n");
        checkouts.index("main");
        make_incomplete(&checkouts, "lane");
        assert_deferred(&checkouts, state, &[checkouts.cache("lane")]);
    }
}

#[test]
fn a_cache_whose_repository_cannot_be_read_protects_every_store() {
    let checkouts = Checkouts::new();
    checkouts.index("main");
    checkouts.prepare("main");
    checkouts.write("main", "shared.rs", "fn changed() {}\n");
    checkouts.index("main");
    // As on an unmounted volume: the root is recorded but gone, and its index too.
    let away = checkouts
        .base()
        .join(blake3::hash(b"/unmounted/lane").to_hex().as_str());
    fs::create_dir(&away).unwrap();
    fs::write(away.join("cache-root"), "/unmounted/lane").unwrap();
    fs::write(away.join("index.lock"), "").unwrap();
    assert_deferred(&checkouts, "unmounted", &[away]);
}

#[test]
fn vectors_go_once_no_complete_index_uses_them() {
    let checkouts = Checkouts::new();
    checkouts.write("main", "gone.rs", "fn gone() {}\n");
    checkouts.index("main");
    checkouts.index("lane");
    checkouts.prepare("main");
    fs::remove_file(checkouts.root("main").join("gone.rs")).unwrap();
    checkouts.write("main", "shared.rs", "fn changed() {}\n");
    checkouts.index("main");
    // A cache that never held an index does not hold the collection up.
    let unindexed = checkouts.base().join("f".repeat(64));
    fs::create_dir(&unindexed).unwrap();
    let first = checkouts.upkeep(DAY);
    assert_eq!(first.collected[0].outcome.removed, 0, "{first:?}");
    assert!(checkouts.has("fn gone() {}\n"));
    let second = checkouts.upkeep(2 * DAY);
    assert_eq!(second.collected[0].outcome.removed, 1, "{second:?}");
    assert!(!checkouts.has("fn gone() {}\n"));
    assert!(checkouts.has("fn shared() {}\n"), "the worktree uses it");
}

#[test]
fn a_cache_not_named_after_its_root_protects_every_store() {
    let checkouts = Checkouts::new();
    checkouts.index("main");
    checkouts.prepare("main");
    checkouts.write("main", "shared.rs", "fn changed() {}\n");
    checkouts.index("main");
    let renamed = checkouts.base().join("e".repeat(64));
    fs::create_dir(&renamed).unwrap();
    let root = tp_kernel::path_codec::encode_path(&checkouts.root("lane"));
    fs::write(renamed.join("cache-root"), root).unwrap();
    fs::write(renamed.join("index.lock"), "").unwrap();
    assert_deferred(&checkouts, "renamed", &[renamed]);
}

/// Keys written under another model must be computed again, not trusted.
#[test]
fn keys_of_another_contract_do_not_make_vectors_look_unused() {
    let checkouts = Checkouts::new();
    checkouts.index("main");
    checkouts.prepare("main");
    Connection::open(checkouts.cache("main").join("index.sqlite3"))
        .unwrap()
        .execute_batch(
            "UPDATE regions SET content_key=zeroblob(32);
             UPDATE meta SET value='another model' WHERE key='region_key_contract';",
        )
        .unwrap();
    for report in collect_for_days(&checkouts) {
        assert_eq!(report.deferred, [], "{report:?}");
    }
    assert!(checkouts.has("fn shared() {}\n"));
    assert_eq!(checkouts.recorded_unused(), 0);
}
