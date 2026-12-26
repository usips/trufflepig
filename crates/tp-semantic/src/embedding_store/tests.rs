use super::*;
use crate::{DIMENSIONS, content_key};
use std::{collections::HashSet, fs, path::PathBuf};

fn vector(axis: usize) -> Embedding {
    let mut values = vec![0.0; DIMENSIONS];
    values[axis % DIMENSIONS] = 1.0;
    Embedding::from_values(&values).unwrap()
}

/// A store inside a scratch cache, as for a root outside Git.
fn location(cache: &Path) -> StoreLocation {
    StoreLocation::resolve(cache, cache).unwrap()
}

/// Stores one vector for each text and returns the store.
fn store_with(location: &StoreLocation, texts: &[&str]) -> EmbeddingStore {
    let mut store = EmbeddingStore::open(location).unwrap();
    let rows: Vec<_> = texts
        .iter()
        .enumerate()
        .map(|(axis, text)| (content_key(text), vector(axis)))
        .collect();
    store
        .put_many(rows.iter().map(|(key, vector)| (key.as_str(), vector)))
        .unwrap();
    store
}

fn has(location: &StoreLocation, text: &str) -> bool {
    EmbeddingSnapshot::open(location)
        .unwrap()
        .get(&ContentKey::of(text))
        .unwrap()
        .is_some()
}

fn store_file(directory: &Path, number: u32) -> PathBuf {
    directory.join(format!("vectors-{number:08}.sqlite3"))
}

#[test]
fn snapshots_ignore_later_writes_and_a_missing_store_is_empty() {
    let cache = tp_test_support::scratch_dir();
    let location = location(cache.path());
    assert!(!has(&location, "a"));
    assert!(!EmbeddingStore::exists(&location).unwrap());
    let mut store = store_with(&location, &["a"]);
    let earlier = EmbeddingSnapshot::open(&location).unwrap();
    store
        .put_many([(content_key("b").as_str(), &vector(1))])
        .unwrap();
    assert!(earlier.get(&ContentKey::of("b")).unwrap().is_none());
    assert!(has(&location, "a") && has(&location, "b"));
}

#[test]
fn an_invalid_row_is_a_miss_that_the_next_write_repairs() {
    let cache = tp_test_support::scratch_dir();
    let location = location(cache.path());
    let mut store = store_with(&location, &["a"]);
    store
        .db
        .execute("UPDATE vectors SET vector=zeroblob(3072)", [])
        .unwrap();
    let snapshot = EmbeddingSnapshot::open(&location).unwrap();
    assert!(snapshot.get(&ContentKey::of("a")).unwrap().is_none());
    assert_eq!(snapshot.invalid_vectors(), 1);
    drop(snapshot);
    store
        .put_many([(content_key("a").as_str(), &vector(4))])
        .unwrap();
    assert!(has(&location, "a"));
}

#[test]
fn a_reader_does_not_wait_for_a_writer() {
    let cache = tp_test_support::scratch_dir();
    let location = location(cache.path());
    let mut store = store_with(&location, &["a"]);
    let writing = store
        .db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    assert!(has(&location, "a"));
    drop(writing);
}

#[test]
fn checkouts_of_one_repository_share_a_store_and_others_keep_their_own() {
    let scratch = tp_test_support::scratch_dir();
    let base = scratch.path().join("base");
    let main = scratch.path().join("main");
    fs::create_dir_all(main.join(".git/worktrees/lane")).unwrap();
    let lane = scratch.path().join("lane");
    fs::create_dir(&lane).unwrap();
    let git_dir = main.join(".git/worktrees/lane");
    fs::write(
        lane.join(".git"),
        format!("gitdir: {}\n", git_dir.display()),
    )
    .unwrap();
    fs::write(git_dir.join("commondir"), "../..\n").unwrap();
    let cache_of = |root: &Path| {
        let root = root.canonicalize().unwrap();
        base.join(
            blake3::hash(root.as_os_str().as_encoded_bytes())
                .to_hex()
                .as_str(),
        )
    };
    let shared = StoreLocation::resolve(&main, &cache_of(&main)).unwrap();
    assert_eq!(
        StoreLocation::resolve(&lane, &cache_of(&lane)).unwrap(),
        shared
    );
    assert!(shared.directory().starts_with(base.join("objects")));
    assert_eq!(StoreLocation::shared_in(&base), []);
    drop(EmbeddingStore::open(&shared).unwrap());
    assert_eq!(StoreLocation::shared_in(&base), [shared]);
    // Scratch can itself be inside a checkout. Only inspect the filesystem
    // root for Git membership, keeping every cache under the test directory.
    let plain = Path::new("/");
    let own = StoreLocation::resolve(plain, &cache_of(plain)).unwrap();
    assert_eq!(own.directory(), cache_of(plain));
    let explicit = scratch.path().join("chosen");
    let chosen = StoreLocation::resolve(&main, &explicit).unwrap();
    assert_eq!(chosen.directory(), explicit);
    assert!(chosen.repository().is_none());
}

/// Overwrites the middle of the closed store file.
fn damage(path: &Path) {
    let mut bytes = fs::read(path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle..middle + 3 * 16384].fill(0xA5);
    fs::write(path, bytes).unwrap();
}

#[test]
fn a_damaged_store_is_set_aside_and_keeps_its_readable_vectors() {
    let cache = tp_test_support::scratch_dir();
    let location = location(cache.path());
    let texts: Vec<_> = (0..400).map(|index| format!("text {index}")).collect();
    let texts: Vec<_> = texts.iter().map(String::as_str).collect();
    let before = {
        let store = store_with(&location, &texts);
        store
            .db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();
        store_file::identity(&store.db).unwrap()
    };
    damage(&store_file(cache.path(), 1));
    let snapshot = EmbeddingSnapshot::open(&location).unwrap();
    let damaged = texts
        .iter()
        .any(|text| snapshot.get(&ContentKey::of(text)).is_err());
    assert!(damaged, "a reader meets the damage and reports it");
    drop(snapshot);
    let store = EmbeddingStore::open(&location).unwrap();
    assert_eq!(store.file.number, 2);
    assert_ne!(store_file::identity(&store.db).unwrap(), before);
    assert!(store_file(cache.path(), 1).is_file(), "kept for inspection");
    let kept = texts.iter().filter(|text| has(&location, text)).count();
    assert!((300..400).contains(&kept), "{kept}");
}

#[test]
fn a_store_that_is_not_a_database_is_replaced_by_the_next_writer() {
    let cache = tp_test_support::scratch_dir();
    let location = location(cache.path());
    drop(store_with(&location, &["a"]));
    fs::write(store_file(cache.path(), 1), vec![0x5A; 40_000]).unwrap();
    assert!(EmbeddingSnapshot::open(&location).is_err());
    drop(store_with(&location, &["b"]));
    assert!(has(&location, "b") && !has(&location, "a"));
}

fn live(texts: &[&str]) -> HashSet<ContentKey> {
    texts.iter().map(|text| ContentKey::of(text)).collect()
}

#[test]
fn a_vector_goes_only_after_two_collections_a_grace_apart() {
    let cache = tp_test_support::scratch_dir();
    let location = location(cache.path());
    let mut store = store_with(&location, &["used", "unused", "returns"]);
    assert!(store.collection_due(0).unwrap());
    let first = store.collect(&live(&["used"]), 1000, || true).unwrap();
    assert_eq!((first.stored, first.unused, first.removed), (3, 2, 0));
    assert!(!store.collection_due(1001).unwrap());
    // Used again in between: its grace starts over.
    let later = 1000 + UNUSED_GRACE_SECONDS;
    let second = store
        .collect(&live(&["used", "returns"]), later, || true)
        .unwrap();
    assert_eq!((second.unused, second.removed), (1, 1));
    assert!(!has(&location, "unused"));
    let third = store
        .collect(&live(&["used"]), later + UNUSED_GRACE_SECONDS, || true)
        .unwrap();
    assert_eq!((third.unused, third.removed), (1, 0));
    assert!(has(&location, "used") && has(&location, "returns"));
}

#[test]
fn a_publication_during_the_collection_cancels_the_deletion() {
    let cache = tp_test_support::scratch_dir();
    let location = location(cache.path());
    let mut store = store_with(&location, &["unused"]);
    store.collect(&live(&["used"]), 0, || true).unwrap();
    let cancelled = store
        .collect(&live(&["used"]), UNUSED_GRACE_SECONDS, || false)
        .unwrap();
    assert_eq!(cancelled.removed, 0);
    assert!(has(&location, "unused"));
    assert!(store.collection_due(UNUSED_GRACE_SECONDS).unwrap());
}

#[test]
fn a_collection_returns_the_space_of_removed_vectors() {
    let cache = tp_test_support::scratch_dir();
    let location = location(cache.path());
    let texts: Vec<_> = (0..2000).map(|index| format!("text {index}")).collect();
    let texts: Vec<_> = texts.iter().map(String::as_str).collect();
    let mut store = store_with(&location, &texts);
    store.collect(&live(&["text 7"]), 0, || true).unwrap();
    let size = || fs::metadata(store_file(cache.path(), 1)).unwrap().len();
    let removed = store
        .collect(&live(&["text 7"]), UNUSED_GRACE_SECONDS, || true)
        .unwrap();
    assert_eq!(removed.removed, 1999);
    assert!(size() < 1024 * 1024, "{}", size());
    assert!(has(&location, "text 7"));
}
