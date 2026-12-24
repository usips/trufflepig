//! Reads the declarations and occurrences a session baseline fingerprints.
use anyhow::Result;
use rusqlite::Connection;
use tp_index::store::file_occurrences;

/// One declaration or occurrence, before fingerprinting.
pub(super) struct SnapshotFact {
    pub(super) category: &'static str,
    pub(super) name: Box<str>,
    pub(super) kind: Box<str>,
    pub(super) container: Option<Box<str>>,
    pub(super) start: usize,
    pub(super) end: usize,
}

/// One file's facts by position.
pub(super) fn snapshot_facts(conn: &Connection, file_id: i64) -> Result<Vec<SnapshotFact>> {
    let mut facts: Vec<SnapshotFact> = file_occurrences(conn, file_id)?
        .into_iter()
        .map(|occurrence| SnapshotFact {
            category: "occurrence",
            name: occurrence.name,
            kind: occurrence.role,
            container: None,
            start: occurrence.start as usize,
            end: occurrence.end as usize,
        })
        .collect();
    let mut declarations = conn.prepare_cached(
        "SELECT d.name,d.kind,d.container,d.start,d.end FROM files f
         JOIN definitions d ON d.id BETWEEN f.first_definition AND f.last_definition
         WHERE f.id=?1",
    )?;
    let mut rows = declarations.query([file_id])?;
    while let Some(row) = rows.next()? {
        facts.push(SnapshotFact {
            category: "declaration",
            name: row.get(0)?,
            kind: row.get(1)?,
            container: row.get(2)?,
            start: row.get::<_, i64>(3)? as usize,
            end: row.get::<_, i64>(4)? as usize,
        });
    }
    facts.sort_by_key(|fact| (fact.start, fact.end, fact.category));
    Ok(facts)
}
