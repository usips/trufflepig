//! A slice that runs out of time keeps what it extracted; the pass that
//! resumes must publish those files as a pass without an interruption would.
use super::Tree;
use super::canonical_index::index_difference;
use crate::store::facts::encode_extraction;
use crate::store::index_checkpoint::TEST_SAVE_BUDGET;
use crate::store::{Store, is_index_warming};
use rusqlite::params;
use std::time::Duration;
use tp_extract::{Extraction, ExtractionStatus, SourceLanguage};
use tp_kernel::coded_error::{ErrorChain, ErrorCode};
use tp_runtime::query_deadline::QueryDeadline;

fn published() -> Tree {
    let mut tree = Tree::new(true);
    tree.write(
        "a.ts",
        "import { shared } from './b.ts';\nexport function first() { shared(); }\n",
    );
    tree.write("b.ts", "export function shared() {}\n");
    tree.write("c.rs", "fn other() { first(); }\n");
    tree.store.index().unwrap();
    tree
}

/// Leaves every facts row as an older extractor would have: another version,
/// and no occurrences or definitions.
fn age_extraction(store: &Store) {
    let older = encode_extraction(&Extraction {
        language: SourceLanguage::TypeScript,
        status: ExtractionStatus::Complete,
        ..Extraction::default()
    });
    store
        .conn
        .execute(
            "UPDATE extraction_cache SET version=version-1,facts=?1",
            [older],
        )
        .unwrap();
    store
        .conn
        .execute_batch(
            "DELETE FROM name_files;
             DELETE FROM definition_rows WHERE id<>(id|131071);",
        )
        .unwrap();
    expect_staged_pass(store);
}

/// The next pass cannot take the unchanged-tree shortcut.
fn expect_staged_pass(store: &Store) {
    store
        .conn
        .execute("UPDATE meta SET value='stale' WHERE key='fingerprint'", [])
        .unwrap();
}

/// Runs a slice that retains `files` new extractions and then runs out of time.
fn interrupt_after(tree: &mut Tree, files: usize) {
    let generation = tree.generation();
    TEST_SAVE_BUDGET.set(Some(files));
    let slice = tree
        .store
        .index_until(QueryDeadline::after(Duration::from_secs(30)));
    TEST_SAVE_BUDGET.set(None);
    assert!(slice.is_err_and(|error| !is_index_warming(&error)));
    assert_eq!(tree.generation(), generation);
}

fn assert_like_a_rebuild(tree: &Tree) {
    let cache = tree.directory.path().join("rebuilt");
    let mut rebuilt = Store::open(&tree.store.root, &cache).unwrap();
    rebuilt.index().unwrap();
    assert_eq!(index_difference(&tree.store.conn, &rebuilt.conn), None);
}

#[test]
fn a_pass_that_runs_out_of_time_preserves_the_previous_publication() {
    let before_any_work = (Duration::ZERO, None);
    let after_one_new_file = (Duration::from_secs(30), Some(1));
    for (budget, saves) in [before_any_work, after_one_new_file] {
        let mut tree = published();
        let generation = tree.generation();
        let coverage = serde_json::to_value(tree.store.coverage().unwrap()).unwrap();
        tree.write("later_a.rs", "pub fn later_a() {}\n");
        tree.write("later_b.rs", "pub fn later_b() {}\n");

        let root = tree.store.root.clone();
        let cache = tree.store.cache.clone();
        let mut store = Store::open_for_reconcile(&root, &cache, QueryDeadline::start()).unwrap();
        TEST_SAVE_BUDGET.set(saves);
        let slice = store.index_until(QueryDeadline::after(budget));
        TEST_SAVE_BUDGET.set(None);
        let error = slice.unwrap_err();
        assert!(
            ErrorCode::TimedOut.matches(&error),
            "{}",
            ErrorChain(&error)
        );
        drop(store);

        let read = Store::open_read(&root, &cache, QueryDeadline::start()).unwrap();
        assert_eq!(read.generation().unwrap(), generation);
        assert_eq!(
            serde_json::to_value(read.coverage().unwrap()).unwrap(),
            coverage
        );
    }
}

#[test]
fn a_resumed_extractor_upgrade_publishes_every_file_it_had_extracted() {
    for retained in 1..3 {
        let mut tree = published();
        age_extraction(&tree.store);
        interrupt_after(&mut tree, retained);
        tree.store.index().unwrap();
        assert_like_a_rebuild(&tree);
    }
}

#[test]
fn a_resumed_pass_repairs_the_damaged_facts_it_had_extracted() {
    let mut tree = published();
    tree.store
        .conn
        .execute(
            "UPDATE extraction_cache SET facts=?1",
            params![b"\x01damaged"],
        )
        .unwrap();
    expect_staged_pass(&tree.store);
    interrupt_after(&mut tree, 1);
    tree.store.index().unwrap();
    assert_like_a_rebuild(&tree);
}

#[test]
fn a_pass_after_publication_restages_no_unchanged_file() {
    let mut tree = published();
    age_extraction(&tree.store);
    interrupt_after(&mut tree, 1);
    tree.store.index().unwrap();
    // Restaged regions get fresh ids.
    let regions = |tree: &Tree| -> String {
        tree.store
            .conn
            .query_row(
                "SELECT group_concat(id) FROM (SELECT id FROM regions ORDER BY id)",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    let before = regions(&tree);
    tree.write("d.rs", "fn added() {}\n");
    tree.store.index().unwrap();
    let after = regions(&tree);
    assert!(after.starts_with(&before), "{before} -> {after}");
    assert_eq!(after.split(',').count(), before.split(',').count() + 1);
}
