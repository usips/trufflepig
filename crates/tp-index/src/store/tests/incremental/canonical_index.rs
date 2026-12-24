//! An id-free rendering of a live index, table by table, so an incremental
//! index can be compared with a full rebuild of the same tree.
use crate::store::tests::occurrence_rows::materialize_occurrences;
use rusqlite::Connection;
use std::collections::BTreeMap;

/// Definition identity without row ids: file path, name, kind, span, container.
const DEFINITION_KEY: &str =
    "{path}|{alias}.name|{alias}.kind|{alias}.start|{alias}.end|coalesce({alias}.container,'-')";

fn definition_key(alias: &str, path: &str) -> String {
    DEFINITION_KEY
        .replace("{alias}", alias)
        .replace("{path}", path)
        .replace('|', "||'|'||")
}

/// Every table's rows as sorted strings; ids, generation, and stat columns are
/// left out because they record when and how a row was written.
pub(super) fn canonical_index(conn: &Connection) -> BTreeMap<&'static str, Vec<String>> {
    materialize_occurrences(conn);
    let target = definition_key("t", "tf.path");
    let source = definition_key("s", "sf.path");
    let queries: [(&str, String); 12] = [
        (
            "files",
            "SELECT path||'|'||coalesce(revision,'-')||'|'||language||'|'||status||'|'||bytes||'|'||module_references FROM files".into(),
        ),
        ("contents", "SELECT revision||'|'||length||'|'||last_line||'|'||hex(bytes) FROM contents".into()),
        (
            "extraction_cache",
            "SELECT revision||'|'||grammar||'|'||version||'|'||hex(facts) FROM extraction_cache".into(),
        ),
        (
            "definitions",
            format!("SELECT {} FROM definitions d JOIN files f ON f.id=d.file_id", definition_key("d", "f.path")),
        ),
        (
            "occurrences",
            format!(
                "SELECT f.path||'|'||o.name||'|'||o.start||'|'||o.end||'|'||o.role||'|'||coalesce({target},'-')
                    ||'|'||json_array_length(o.candidates)||'|'||coalesce((SELECT group_concat(k,';') FROM (
                        SELECT {target} AS k FROM json_each(o.candidates) j
                        JOIN definitions t ON t.id=j.value JOIN files tf ON tf.id=t.file_id ORDER BY j.key)),'')
                    ||'|'||o.provenance
                 FROM occurrence_facts o JOIN files f ON f.id=o.file_id
                 LEFT JOIN definitions t ON t.id=o.target LEFT JOIN files tf ON tf.id=t.file_id"
            ),
        ),
        (
            "relationships",
            format!(
                "SELECT f.path||'|'||{source}||'|'||coalesce({target},'-')||'|'||r.kind||'|'||r.start||'|'||r.end||'|'||r.provenance
                 FROM relationships r JOIN files f ON f.id=r.file_id
                 JOIN definitions s ON s.id=r.source JOIN files sf ON sf.id=s.file_id
                 LEFT JOIN definitions t ON t.id=r.target LEFT JOIN files tf ON tf.id=t.file_id"
            ),
        ),
        (
            "regions",
            "SELECT f.path||'|'||r.start||'|'||r.end||'|'||r.name||'|'||r.kind||'|'||coalesce(hex(r.content_key),'-')
             FROM regions r JOIN files f ON f.id=r.file_id"
                .into(),
        ),
        (
            "documents",
            "SELECT coalesce(f.path,'orphan')||'|'||coalesce(r.start,'-')
             FROM documents d LEFT JOIN regions r ON r.id=d.rowid LEFT JOIN files f ON f.id=r.file_id"
                .into(),
        ),
        (
            "regions_without_documents",
            "SELECT r.id FROM regions r WHERE r.id NOT IN (SELECT rowid FROM documents)".into(),
        ),
        (
            "name_files",
            "SELECT n.name||'|'||f.path FROM name_files p JOIN names n ON n.id=p.name_id JOIN files f ON f.id=p.file_id".into(),
        ),
        (
            "files_without_their_facts",
            "SELECT f.path FROM files f LEFT JOIN extraction_cache c ON c.id=f.facts_id
             WHERE f.revision IS NOT c.revision"
                .into(),
        ),
        (
            "meta",
            "SELECT key||'|'||value FROM meta WHERE key IN ('coverage','fingerprint','regions_contract','root')".into(),
        ),
    ];
    let mut tables: BTreeMap<&'static str, Vec<String>> = queries
        .into_iter()
        .map(|(table, query)| {
            let mut statement = conn
                .prepare(&query)
                .unwrap_or_else(|error| panic!("{table}: {error}"));
            let mut rows: Vec<String> = statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap_or_else(|error| panic!("{table}: {error}"));
            rows.sort();
            (table, rows)
        })
        .collect();
    tables.insert("document_terms", document_terms(conn));
    tables
}

/// Every document's indexed terms with their column and position; a contentless
/// table reads its columns back as NULL.
fn document_terms(conn: &Connection) -> Vec<String> {
    conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS temp.document_terms USING fts5vocab(main,documents,instance);",
    )
    .unwrap();
    let mut statement = conn
        .prepare(
            "SELECT coalesce(f.path,'orphan')||'|'||coalesce(r.start,'-')||'|'||v.col||'|'||v.offset||'|'||v.term
             FROM temp.document_terms v LEFT JOIN regions r ON r.id=v.doc LEFT JOIN files f ON f.id=r.file_id",
        )
        .unwrap();
    let mut terms: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    terms.sort();
    terms
}

/// Panics with the first difference between two indexes of the same tree.
pub(super) fn assert_same_index(step: &str, incremental: &Connection, rebuilt: &Connection) {
    if let Some(difference) = index_difference(incremental, rebuilt) {
        panic!("{step}: {difference}");
    }
}

/// The first differing rows of the first differing table, a dangling reference,
/// or a damaged lexical index; `None` when both describe the same facts.
pub(super) fn index_difference(incremental: &Connection, rebuilt: &Connection) -> Option<String> {
    let incremental_rows = canonical_index(incremental);
    let rebuilt_rows = canonical_index(rebuilt);
    for (table, rows) in &rebuilt_rows {
        let other = &incremental_rows[table];
        if other == rows {
            continue;
        }
        let missing: Vec<_> = rows
            .iter()
            .filter(|row| !other.contains(row))
            .take(3)
            .collect();
        let extra: Vec<_> = other
            .iter()
            .filter(|row| !rows.contains(row))
            .take(3)
            .collect();
        return Some(format!(
            "table {table} differs ({} incremental vs {} rebuilt rows)\nmissing: {missing:#?}\nextra: {extra:#?}",
            other.len(),
            rows.len()
        ));
    }
    let dangling: i64 = incremental
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })
        .unwrap();
    if dangling > 0 {
        return Some(format!("{dangling} dangling references"));
    }
    incremental
        .execute_batch("INSERT INTO documents(documents) VALUES('integrity-check');")
        .err()
        .map(|error| format!("FTS integrity: {error}"))
}
