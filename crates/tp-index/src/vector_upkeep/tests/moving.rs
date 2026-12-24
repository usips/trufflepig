//! Vectors of older per-root caches are moved, never computed again.
use super::*;

#[test]
fn older_caches_move_into_the_store_and_are_not_computed_again() {
    let checkouts = Checkouts::new();
    checkouts.index("main");
    checkouts.write("lane", "own.rs", "fn own() {}\n");
    checkouts.index("lane");
    write_legacy(&checkouts.cache("main"), &["fn shared() {}\n"]);
    write_legacy(
        &checkouts.cache("lane"),
        &["fn shared() {}\n", "fn own() {}\n"],
    );
    let report = checkouts.upkeep(0);
    let added: u64 = report.moved.iter().map(|moved| moved.added).sum();
    assert_eq!((added, report.kept.len()), (2, 0), "{report:?}");
    for name in ["main", "lane"] {
        assert_eq!(legacy_rows(&checkouts.cache(name)), 0);
        let status = checkouts.prepare_without_inference(name);
        assert_eq!(status.state, PreparationState::Completed);
    }
    assert!(checkouts.upkeep(1).moved.is_empty());
}

#[test]
fn preparation_moves_older_vectors_of_every_checkout_first() {
    let checkouts = Checkouts::new();
    checkouts.index("main");
    checkouts.index("lane");
    write_legacy(&checkouts.cache("main"), &["fn shared() {}\n"]);
    let status = checkouts.prepare_without_inference("lane");
    assert_eq!(status.state, PreparationState::Completed);
}

#[test]
fn a_running_preparation_keeps_its_older_cache_until_it_ends() {
    let checkouts = Checkouts::new();
    checkouts.index("main");
    let cache = checkouts.cache("main");
    write_legacy(&cache, &["fn shared() {}\n"]);
    let lease = FileLock::exclusive(&cache.join(semantic_preparation::LEASE_FILE)).unwrap();
    assert_eq!(checkouts.upkeep(0).moved.len(), 1);
    assert!(checkouts.has("fn shared() {}\n"));
    assert_eq!(legacy_rows(&cache), 1);
    // It may still add a vector, which the next pass picks up.
    write_legacy_row(&cache, "fn late() {}\n");
    drop(lease);
    assert_eq!(checkouts.upkeep(1).moved[0].added, 1);
    assert!(checkouts.has("fn late() {}\n"));
    assert_eq!(legacy_rows(&cache), 0);
}

fn write_legacy_row(cache: &Path, text: &str) {
    let conn = Connection::open(cache.join(LEGACY_DATABASE)).unwrap();
    let key = content_key(text);
    conn.execute(
        "INSERT INTO embeddings SELECT ?1,vector,99 FROM embeddings LIMIT 1",
        [&key],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO embedding_provenance
         SELECT ?1,model_revision,input_version,dimensions,normalization,manifest_digest
         FROM embedding_provenance LIMIT 1",
        [&key],
    )
    .unwrap();
}

#[test]
fn a_cache_that_cannot_be_moved_is_reported_and_kept() {
    let checkouts = Checkouts::new();
    checkouts.index("main");
    checkouts.index("lane");
    write_legacy(&checkouts.cache("main"), &["fn shared() {}\n"]);
    Connection::open(checkouts.cache("main").join(LEGACY_DATABASE))
        .unwrap()
        .pragma_update(None, "user_version", 7)
        .unwrap();
    let garbage = vec![0x5A; 40_000];
    fs::write(checkouts.cache("lane").join(LEGACY_DATABASE), &garbage).unwrap();
    for now in [0, 1] {
        let report = checkouts.upkeep(now);
        assert_eq!(report.kept.len(), 2, "{report:?}");
        assert!(report.moved.is_empty());
    }
    assert_eq!(legacy_rows(&checkouts.cache("main")), 1);
    let kept = fs::read(checkouts.cache("lane").join(LEGACY_DATABASE)).unwrap();
    assert_eq!(kept, garbage);
}

#[test]
fn a_running_move_is_visible_from_every_checkout() {
    let checkouts = Checkouts::new();
    checkouts.index("main");
    checkouts.index("lane");
    let moving = |name| is_moving(&checkouts.root(name), &checkouts.cache(name));
    assert!(!moving("main"), "a store without imports");
    write_legacy(&checkouts.cache("main"), &["fn shared() {}\n"]);
    checkouts.upkeep(0);
    assert!(!moving("main") && !moving("lane"));
    let import = FileLock::exclusive(&checkouts.location().directory().join(IMPORT_LOCK)).unwrap();
    assert!(moving("main") && moving("lane"));
    drop(import);
    assert!(!moving("lane"));
}
