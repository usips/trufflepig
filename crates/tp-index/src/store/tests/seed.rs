use crate::store::Store;
use crate::store::facts::{decode_extraction, encode_extraction};
use crate::store::seed::{SeedOutcome, ensure_seeded, ensure_seeded_with_limit, read_seed_outcome};
use rusqlite::{Connection, params};
use std::fs;
use std::path::{Path, PathBuf};
use tp_extract::Definition;
use tp_kernel::path_codec::encode_path;

struct SeedFixture {
    _directory: tempfile::TempDir,
    member_root: PathBuf,
    member_cache: PathBuf,
    worktree_root: PathBuf,
    worktree_cache: PathBuf,
}

/// A published member store and an identical, unindexed worktree beside it.
fn fixture() -> SeedFixture {
    let directory = tp_test_support::scratch_dir();
    let member_root = directory.path().join("member");
    let worktree_root = directory.path().join("worktree");
    for root in [&member_root, &worktree_root] {
        fs::create_dir(root).unwrap();
        fs::write(root.join("lib.rs"), "fn seeded_value() {}\n").unwrap();
        fs::write(root.join("notes.md"), "seed notes\n").unwrap();
    }
    let member_cache = directory.path().join("member-cache");
    let worktree_cache = directory.path().join("worktree-cache");
    Store::open(&member_root, &member_cache)
        .unwrap()
        .index()
        .unwrap();
    SeedFixture {
        _directory: directory,
        member_root,
        member_cache,
        worktree_root,
        worktree_cache,
    }
}

fn meta(cache: &Path, key: &str) -> String {
    Connection::open(cache.join("index.sqlite3"))
        .unwrap()
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |row| {
            row.get(0)
        })
        .unwrap()
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

/// Adds a definition named `seeded_marker` to the member's cached Rust facts.
fn plant_marker(member_cache: &Path) {
    let conn = Connection::open(member_cache.join("index.sqlite3")).unwrap();
    let (revision, version, facts): (String, i64, Vec<u8>) = conn
        .query_row(
            "SELECT revision,version,facts FROM extraction_cache WHERE grammar='rs'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let mut extraction = decode_extraction(&facts).unwrap();
    extraction.definitions.push(Definition {
        name: "seeded_marker".into(),
        kind: tp_extract::DefinitionKind::Function,
        start: 0,
        end: 2,
        container: None,
    });
    conn.execute(
        "UPDATE extraction_cache SET facts=?1 WHERE revision=?2 AND grammar='rs' AND version=?3",
        params![encode_extraction(&extraction), revision, version],
    )
    .unwrap();
}

fn seed_leftovers(cache: &Path) -> Vec<String> {
    fs::read_dir(cache)
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.contains(".seed"))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn seeded_store_has_no_publication_until_indexed() {
    let fixture = fixture();
    let source_rows = count(
        &Connection::open(fixture.member_cache.join("index.sqlite3")).unwrap(),
        "SELECT count(*) FROM extraction_cache",
    );
    assert!(source_rows >= 1);
    let outcome = ensure_seeded(
        &fixture.member_cache,
        &fixture.worktree_root,
        &fixture.worktree_cache,
    );
    assert_eq!(
        outcome,
        SeedOutcome::Seeded {
            extraction_rows: source_rows as u64,
        }
    );
    let store = Store::open(&fixture.worktree_root, &fixture.worktree_cache).unwrap();
    assert_eq!(store.generation().unwrap(), 0);
    assert!(store.publication().unwrap().is_none());
    assert_eq!(
        meta(&fixture.worktree_cache, "root"),
        encode_path(&fixture.worktree_root.canonicalize().unwrap())
    );
    assert_ne!(
        meta(&fixture.worktree_cache, "index_epoch"),
        meta(&fixture.member_cache, "index_epoch")
    );
    assert_eq!(
        count(&store.conn, "SELECT count(*) FROM extraction_cache"),
        source_rows
    );
    assert_eq!(count(&store.conn, "SELECT count(*) FROM files"), 0);
    assert!(
        !fixture.worktree_cache.join("preparation.sqlite3").exists()
            && seed_leftovers(&fixture.worktree_cache).is_empty()
    );
    let recorded = read_seed_outcome(&fixture.worktree_cache).unwrap();
    assert_eq!(recorded["outcome"], "seeded");
    assert_eq!(recorded["extraction_rows"], source_rows);
    assert_eq!(recorded["source"], encode_path(&fixture.member_cache));
    drop(store);
    assert_eq!(
        ensure_seeded(
            &fixture.member_cache,
            &fixture.worktree_root,
            &fixture.worktree_cache
        ),
        SeedOutcome::Present
    );
    assert_eq!(
        read_seed_outcome(&fixture.worktree_cache).unwrap(),
        recorded
    );
}

#[test]
fn seeded_identical_tree_reuses_extraction_facts() {
    let fixture = fixture();
    plant_marker(&fixture.member_cache);
    ensure_seeded(
        &fixture.member_cache,
        &fixture.worktree_root,
        &fixture.worktree_cache,
    );
    let mut store = Store::open(&fixture.worktree_root, &fixture.worktree_cache).unwrap();
    store.index().unwrap();
    assert_eq!(
        count(
            &store.conn,
            "SELECT count(*) FROM definitions WHERE name='seeded_marker'"
        ),
        1
    );
    let publication = store.publication().unwrap().unwrap();
    assert_eq!(publication.generation, 1);
    assert_eq!(
        publication.root,
        encode_path(&fixture.worktree_root.canonicalize().unwrap())
    );
}

#[test]
fn seeded_modified_file_reextracts() {
    let fixture = fixture();
    plant_marker(&fixture.member_cache);
    fs::write(
        fixture.worktree_root.join("lib.rs"),
        "fn seeded_value() {}\nfn worktree_only() {}\n",
    )
    .unwrap();
    ensure_seeded(
        &fixture.member_cache,
        &fixture.worktree_root,
        &fixture.worktree_cache,
    );
    let mut store = Store::open(&fixture.worktree_root, &fixture.worktree_cache).unwrap();
    store.index().unwrap();
    assert_eq!(
        count(
            &store.conn,
            "SELECT count(*) FROM definitions WHERE name='seeded_marker'"
        ),
        0
    );
    assert_eq!(
        count(
            &store.conn,
            "SELECT count(*) FROM definitions WHERE name='worktree_only'"
        ),
        1
    );
}

#[test]
fn seed_succeeds_under_live_source_writer() {
    let fixture = fixture();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fixture.member_cache.join("index.lock"))
        .unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    let writer = Store::open(&fixture.member_root, &fixture.member_cache).unwrap();
    writer.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    let outcome = ensure_seeded(
        &fixture.member_cache,
        &fixture.worktree_root,
        &fixture.worktree_cache,
    );
    assert!(matches!(outcome, SeedOutcome::Seeded { .. }), "{outcome:?}");
    writer.conn.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        Store::open(&fixture.worktree_root, &fixture.worktree_cache)
            .unwrap()
            .generation()
            .unwrap(),
        0
    );
}

#[test]
fn seed_skips_oversize_facts_and_is_idempotent() {
    let fixture = fixture();
    let outcome = ensure_seeded_with_limit(
        &fixture.member_cache,
        &fixture.worktree_root,
        &fixture.worktree_cache,
        1,
    );
    assert_eq!(
        outcome,
        SeedOutcome::Skipped("member facts exceed seed limit")
    );
    assert!(!fixture.worktree_cache.join("index.sqlite3").exists());
    assert!(seed_leftovers(&fixture.worktree_cache).is_empty());
    assert!(matches!(
        ensure_seeded(
            &fixture.member_cache,
            &fixture.worktree_root,
            &fixture.worktree_cache
        ),
        SeedOutcome::Seeded { .. }
    ));
    assert_eq!(
        ensure_seeded(
            &fixture.member_cache,
            &fixture.worktree_root,
            &fixture.worktree_cache
        ),
        SeedOutcome::Present
    );
    assert!(seed_leftovers(&fixture.worktree_cache).is_empty());
}

#[test]
fn seed_skips_a_member_index_of_another_schema() {
    let fixture = fixture();
    Connection::open(fixture.member_cache.join("index.sqlite3"))
        .unwrap()
        .pragma_update(None, "user_version", 2)
        .unwrap();
    assert_eq!(
        ensure_seeded(
            &fixture.member_cache,
            &fixture.worktree_root,
            &fixture.worktree_cache,
        ),
        SeedOutcome::Skipped("member index has another schema")
    );
    assert!(!fixture.worktree_cache.join("index.sqlite3").exists());
}

#[test]
fn seed_limit_ignores_member_bytes_it_does_not_copy() {
    let fixture = fixture();
    let index = fixture.member_cache.join("index.sqlite3");
    let facts = count(
        &Connection::open(&index).unwrap(),
        "SELECT sum(length(facts)) FROM extraction_cache",
    );
    let limit = u64::try_from(facts).unwrap();
    assert!(fs::metadata(&index).unwrap().len() > limit);
    let outcome = ensure_seeded_with_limit(
        &fixture.member_cache,
        &fixture.worktree_root,
        &fixture.worktree_cache,
        limit,
    );
    assert!(matches!(outcome, SeedOutcome::Seeded { .. }), "{outcome:?}");
}

#[test]
fn a_copy_that_fails_after_its_first_rows_leaves_no_staged_file() {
    let fixture = fixture();
    Connection::open(fixture.member_cache.join("index.sqlite3"))
        .unwrap()
        .execute_batch(
            "ALTER TABLE extraction_cache RENAME TO copied_rows;
             CREATE VIEW extraction_cache AS
               SELECT revision,grammar,version,facts FROM copied_rows
               UNION ALL SELECT 'refused','rs',1,NULL;",
        )
        .unwrap();
    assert_eq!(
        ensure_seeded(
            &fixture.member_cache,
            &fixture.worktree_root,
            &fixture.worktree_cache,
        ),
        SeedOutcome::Skipped("seed failed")
    );
    let recorded = read_seed_outcome(&fixture.worktree_cache).unwrap();
    let error = recorded["error"].as_str().unwrap();
    assert!(error.contains("copy member extraction facts"), "{error}");
    assert!(seed_leftovers(&fixture.worktree_cache).is_empty());
    assert!(!fixture.worktree_cache.join("index.sqlite3").exists());
}

/// A killed seed leaves a staged file, here a complete one with a planted fact.
#[test]
fn a_staged_file_left_by_a_killed_seed_is_never_used() {
    let fixture = fixture();
    let leave_staged_file = || {
        fs::create_dir_all(&fixture.worktree_cache).unwrap();
        let staged = fixture.worktree_cache.join("index.sqlite3.seed");
        fs::copy(fixture.member_cache.join("index.sqlite3"), &staged).unwrap();
        let conn = Connection::open(&staged).unwrap();
        conn.execute("UPDATE extraction_cache SET revision='left over'", [])
            .unwrap();
        drop(conn);
        fs::write(
            fixture.worktree_cache.join("index.sqlite3.seed-journal"),
            "x",
        )
        .unwrap();
    };

    leave_staged_file();
    let skipped = ensure_seeded_with_limit(
        &fixture.member_cache,
        &fixture.worktree_root,
        &fixture.worktree_cache,
        1,
    );
    assert_eq!(
        skipped,
        SeedOutcome::Skipped("member facts exceed seed limit")
    );
    assert!(seed_leftovers(&fixture.worktree_cache).is_empty());
    assert!(!fixture.worktree_cache.join("index.sqlite3").exists());

    leave_staged_file();
    let seeded = ensure_seeded(
        &fixture.member_cache,
        &fixture.worktree_root,
        &fixture.worktree_cache,
    );
    assert!(matches!(seeded, SeedOutcome::Seeded { .. }), "{seeded:?}");
    assert!(seed_leftovers(&fixture.worktree_cache).is_empty());
    let index = Connection::open(fixture.worktree_cache.join("index.sqlite3")).unwrap();
    assert_eq!(
        count(
            &index,
            "SELECT count(*) FROM extraction_cache WHERE revision='left over'"
        ),
        0
    );
}
