//! Damaged facts and contents cost work, never wrong rows.
use super::*;
use crate::store::scan::TEST_PASS_START_SKEW_NS;

const CALLER: &str = "fn caller() { target(); }\n";

fn indexed() -> (tempfile::TempDir, Store) {
    let (directory, mut store) = fixture();
    std::fs::write(store.root.join("caller.rs"), CALLER).unwrap();
    std::fs::write(store.root.join("target.rs"), "pub fn target() {}\n").unwrap();
    store.index().unwrap();
    (directory, store)
}

fn facts_of(store: &Store, path: &str) -> Vec<u8> {
    store
        .conn
        .query_row(
            "SELECT c.facts FROM files f JOIN extraction_cache c ON c.id=f.facts_id WHERE f.path=?1",
            [path],
            |row| row.get(0),
        )
        .unwrap()
}

fn set_facts(store: &Store, path: &str, facts: &[u8]) {
    let changed = store
        .conn
        .execute(
            "UPDATE extraction_cache SET facts=?2 WHERE id=(SELECT facts_id FROM files WHERE path=?1)",
            rusqlite::params![path, facts],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

fn sites(store: &Store, name: &str) -> Vec<String> {
    let mut lookup = OccurrenceLookup::new(&store.conn, name).unwrap();
    let mut rows = Vec::new();
    for file in lookup.files("", "").unwrap() {
        for site in lookup.sites(&file).unwrap() {
            rows.push(format!("{} {site:?}", file.path));
        }
    }
    rows
}

#[test]
fn readers_answer_alike_from_damaged_truncated_and_missing_facts() {
    let (_directory, store) = indexed();
    let expected = sites(&store, "target");
    assert_eq!(expected.len(), 2);
    let edges = call_edges(&store.conn, "caller.rs", 0, 1).unwrap().len();
    assert_eq!(edges, 1);
    let intact = facts_of(&store, "caller.rs");
    let mut flipped = intact.clone();
    *flipped.last_mut().unwrap() ^= 1;
    for damaged in [&flipped[..], &intact[..intact.len() / 2], b"", b"{}"] {
        set_facts(&store, "caller.rs", damaged);
        assert_eq!(sites(&store, "target"), expected);
        assert_eq!(
            call_edges(&store.conn, "caller.rs", 0, 1).unwrap().len(),
            edges
        );
    }
    store
        .conn
        .execute("DELETE FROM extraction_cache", [])
        .unwrap();
    assert_eq!(sites(&store, "target"), expected);
}

/// Makes the publication look like another build's.
fn stage_everything_next(store: &Store) {
    store
        .conn
        .execute_batch(
            "UPDATE meta SET value='stale' WHERE key IN ('rows_contract','fingerprint');",
        )
        .unwrap();
}

#[test]
fn a_pass_replaces_damaged_facts() {
    let (_directory, mut store) = indexed();
    let intact = facts_of(&store, "caller.rs");
    set_facts(&store, "caller.rs", b"\x01damaged");
    std::fs::write(store.root.join("target.rs"), "pub fn target() { }\n").unwrap();
    store.index().unwrap();
    assert_ne!(
        facts_of(&store, "caller.rs"),
        intact,
        "an edit elsewhere does not read this file"
    );
    assert_eq!(sites(&store, "target").len(), 2, "queries extract it again");
    stage_everything_next(&store);
    store.index().unwrap();
    assert_eq!(facts_of(&store, "caller.rs"), intact);
    assert_eq!(sites(&store, "target").len(), 2);
}

#[test]
fn an_edit_over_damaged_facts_drops_the_old_postings() {
    let (_directory, mut store) = indexed();
    set_facts(&store, "caller.rs", b"\x01damaged");
    std::fs::write(store.root.join("caller.rs"), "fn caller() { other(); }\n").unwrap();
    store.index().unwrap();
    assert_eq!(sites(&store, "target").len(), 1);
    let postings: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM name_files p JOIN names n ON n.id=p.name_id WHERE n.name='target'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(postings, 1);
}

/// A finished extraction overwrites the cancelled one under the same key, so
/// the names it adds are not in the facts the row held before.
#[test]
fn a_cancelled_extraction_that_finishes_gains_its_postings() {
    let (_directory, mut store) = indexed();
    let expected = sites(&store, "target");
    let cancelled = tp_extract::Extraction {
        language: tp_extract::SourceLanguage::Rust,
        status: tp_extract::ExtractionStatus::Cancelled,
        ..tp_extract::Extraction::default()
    };
    set_facts(&store, "caller.rs", &facts::encode_extraction(&cancelled));
    store
        .conn
        .execute_batch(
            "DELETE FROM name_files WHERE file_id=(SELECT id FROM files WHERE path='caller.rs');
             UPDATE files SET status='cancelled' WHERE path='caller.rs';
             UPDATE meta SET value='stale' WHERE key='fingerprint';",
        )
        .unwrap();
    assert_eq!(sites(&store, "target").len(), 1);
    store.index().unwrap();
    assert_eq!(sites(&store, "target"), expected);
}

#[test]
fn a_pass_that_reads_damaged_contents_replaces_the_index() {
    // The pass clock runs ahead, so the caller's recorded stat is trusted and
    // its bytes come from the index.
    TEST_PASS_START_SKEW_NS.set(60_000_000_000);
    let (_directory, mut store) = indexed();
    store
        .conn
        .execute_batch("UPDATE contents SET bytes=x'00'; DELETE FROM extraction_cache;")
        .unwrap();
    stage_everything_next(&store);
    let error = store.index().unwrap_err();
    assert!(error.is_damaged_contents(), "{error}");
    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), 1);
    assert_eq!(sites(&store, "target").len(), 2);
    TEST_PASS_START_SKEW_NS.set(0);
}
