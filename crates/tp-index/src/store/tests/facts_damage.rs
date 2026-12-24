//! Damaged facts and contents cost work, never wrong rows.
use super::*;
use crate::search::{InvocationDirectory, Query, reference_query, references};
use crate::store::scan::TEST_PASS_START_SKEW_NS;

const CALLER: &str = "fn caller() { target(); }\n";

fn indexed() -> (tempfile::TempDir, Store) {
    let (directory, mut store) = fixture();
    std::fs::write(store.root.join("caller.rs"), CALLER).unwrap();
    std::fs::write(store.root.join("target.rs"), "pub fn target() {}\n").unwrap();
    store.index().unwrap();
    (directory, store)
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
    let intact = stored(&store, "facts", "caller.rs");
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

/// The stored bytes that a damage case overwrites, for one file.
fn stored(store: &Store, column: &str, path: &str) -> Vec<u8> {
    let sql = match column {
        "facts" => {
            "SELECT c.facts FROM files f JOIN extraction_cache c ON c.id=f.facts_id WHERE f.path=?1"
        }
        _ => "SELECT c.bytes FROM files f JOIN contents c ON c.revision=f.revision WHERE f.path=?1",
    };
    store.conn.query_row(sql, [path], |row| row.get(0)).unwrap()
}

fn damage(store: &Store, column: &str, path: &str) {
    let sql = match column {
        "facts" => {
            "UPDATE extraction_cache SET facts=x'0100' WHERE id=(SELECT facts_id FROM files WHERE path=?1)"
        }
        _ => {
            "UPDATE contents SET bytes=x'0100' WHERE revision=(SELECT revision FROM files WHERE path=?1)"
        }
    };
    assert_eq!(store.conn.execute(sql, [path]).unwrap(), 1);
}

fn refs(store: &Store) -> crate::results::ResultSet {
    let query = reference_query("target").unwrap();
    references(store, &query).unwrap()
}

fn hits(found: &crate::results::ResultSet) -> serde_json::Value {
    serde_json::to_value(&found.hits).unwrap()
}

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

#[test]
fn a_file_without_facts_or_contents_is_left_out_of_refs() {
    let (_directory, mut store) = indexed();
    damage(&store, "facts", "caller.rs");
    damage(&store, "contents", "caller.rs");
    std::fs::write(store.root.join("caller.rs"), "fn caller() {}\n").unwrap();
    let found = refs(&store);
    assert_eq!(found.hits.len(), 1, "the declaration in target.rs");
    assert!(found.truncated);
    assert_eq!(
        found.coverage["unsearched_paths"],
        serde_json::json!(["caller.rs (damaged_contents)"])
    );
    let query = Query::parse("target").unwrap();
    assert_eq!(refs(&store).coverage["damaged_files"], 1);
    let named = crate::search::definitions(&store, &query, &InvocationDirectory::root());
    assert_eq!(named.unwrap().hits.len(), 1);
    store.index().unwrap();
    assert!(refs(&store).coverage["damaged_files"].is_null());
}

#[test]
fn damage_the_disk_cannot_replace_costs_only_that_files_hits() {
    let (_directory, mut store) = indexed();
    damage(&store, "contents", "caller.rs");
    std::fs::write(
        store.root.join("caller.rs"),
        "fn caller() { target(); } // new\n",
    )
    .unwrap();
    let named = |store: &Store, name: &str| {
        let query = Query::parse(name).unwrap();
        crate::search::definitions(store, &query, &InvocationDirectory::root()).unwrap()
    };
    let lost = named(&store, "caller");
    assert!(lost.hits.is_empty() && lost.truncated);
    assert_eq!(lost.coverage["damaged_files"], 1);
    assert_eq!(
        lost.coverage["unsearched_paths"],
        serde_json::json!(["caller.rs (damaged_contents)"])
    );
    let other = named(&store, "target");
    assert_eq!(other.hits.len(), 1);
    assert!(other.coverage["damaged_files"].is_null());
    assert_eq!(refs(&store).hits.len(), 2, "the recheck reads the new file");

    let revision: String = store
        .conn
        .query_row(
            "SELECT revision FROM files WHERE path='caller.rs'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let error = read_content(&store.conn, &revision)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("caller.rs") && error.contains("trufflepig index"),
        "{error}"
    );
    store.index().unwrap();
    assert_eq!(named(&store, "caller").hits.len(), 1);
}

/// The pass looks up the Rojo project in the published configuration, whose
/// bytes are lost here because the file changed too.
#[test]
fn a_damaged_configuration_that_also_changed_does_not_stop_the_pass() {
    let (_directory, mut store) = indexed();
    let config = store.root.join("trufflepig.json");
    std::fs::write(&config, "{\"rojo_project\":\"a.json\"}").unwrap();
    store.index().unwrap();
    damage(&store, "contents", "trufflepig.json");
    std::fs::write(&config, "{\"rojo_project\":\"b.json\"}").unwrap();
    let generation = store.generation().unwrap();
    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), generation + 1);
}

/// Two files with the same bytes share one facts row, so finishing its
/// cancelled extraction must give both their postings.
#[test]
fn a_cancelled_extraction_shared_by_two_files_finishes_for_both() {
    let (_directory, mut store) = indexed();
    std::fs::write(store.root.join("twin.rs"), CALLER).unwrap();
    store.index().unwrap();
    let expected = sites(&store, "target");
    assert_eq!(expected.len(), 3);
    let cancelled = tp_extract::Extraction {
        language: tp_extract::SourceLanguage::Rust,
        status: tp_extract::ExtractionStatus::Cancelled,
        ..tp_extract::Extraction::default()
    };
    set_facts(&store, "caller.rs", &facts::encode_extraction(&cancelled));
    store
        .conn
        .execute_batch(
            "DELETE FROM name_files WHERE file_id IN (SELECT id FROM files WHERE path<>'target.rs');
             UPDATE files SET status='cancelled' WHERE path<>'target.rs';
             UPDATE meta SET value='stale' WHERE key='fingerprint';",
        )
        .unwrap();
    store.index().unwrap();
    assert_eq!(sites(&store, "target"), expected);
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

/// Facts were lost too, so the pass itself needs the bytes.
#[test]
fn a_pass_that_meets_damaged_contents_reads_the_files_on_disk() {
    TEST_PASS_START_SKEW_NS.set(60_000_000_000);
    let (_directory, mut store) = indexed();
    store
        .conn
        .execute_batch(
            "UPDATE contents SET bytes=x'00'; DELETE FROM extraction_cache;
             UPDATE meta SET value='stale' WHERE key IN ('rows_contract','fingerprint');",
        )
        .unwrap();
    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), 2, "the index was kept");
    assert_eq!(sites(&store, "target").len(), 2);
    let source = read_content(
        &store.conn,
        &ContentRevision::of(CALLER.as_bytes()).to_string(),
    );
    assert_eq!(source.unwrap().unwrap(), CALLER.as_bytes());
    TEST_PASS_START_SKEW_NS.set(0);
}
