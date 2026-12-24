//! Edits to the index rather than the tree: what an upgrade, an interruption,
//! or a damaged row leaves behind.
use super::Tree;
use crate::store::facts::encode_extraction;
use crate::store::index_checkpoint::TEST_SAVE_BUDGET;
use crate::store::republish_request::report_damage;
use rusqlite::OptionalExtension;
use std::time::Duration;
use tp_extract::{Extraction, ExtractionStatus, SourceLanguage};
use tp_runtime::query_deadline::QueryDeadline;

/// Leaves every facts row as an older extractor would have: another version,
/// and no occurrences or definitions.
pub(super) fn age_extraction(tree: &Tree) {
    let older = encode_extraction(&Extraction {
        language: SourceLanguage::TypeScript,
        status: ExtractionStatus::Complete,
        ..Extraction::default()
    });
    let conn = &tree.store.conn;
    conn.execute(
        "UPDATE extraction_cache SET version=version-1,facts=?1",
        [older],
    )
    .unwrap();
    conn.execute_batch(
        "DELETE FROM name_files;
         DELETE FROM definition_rows WHERE id<>(id|131071);
         UPDATE meta SET value='stale' WHERE key IN ('rows_contract','fingerprint');",
    )
    .unwrap();
}

/// Runs a bounded slice that fails once it has retained `files` extractions.
pub(super) fn interrupted_slice(tree: &mut Tree, files: usize) {
    TEST_SAVE_BUDGET.set(Some(files));
    let deadline = QueryDeadline::after(Duration::from_secs(30));
    let _ = tree.store.index_until(deadline);
    TEST_SAVE_BUDGET.set(None);
}

/// Damages the stored facts or contents of a published file, as a reader reports it.
pub(super) fn damage(tree: &Tree, path: &str, facts: bool) {
    let conn = &tree.store.conn;
    let revision: Option<String> = conn
        .query_row(
            "SELECT revision FROM files WHERE path=?1 AND revision IS NOT NULL",
            [path],
            |row| row.get(0),
        )
        .optional()
        .unwrap();
    let Some(revision) = revision else {
        return;
    };
    let sql = if facts {
        "UPDATE extraction_cache SET facts=x'0100' WHERE revision=?1"
    } else {
        "UPDATE contents SET bytes=x'0100' WHERE revision=?1"
    };
    conn.execute(sql, [&revision]).unwrap();
    report_damage(conn, &revision);
}
