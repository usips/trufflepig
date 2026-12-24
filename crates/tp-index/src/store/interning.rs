//! Interned text of the live index: names, definition kinds, and provenances
//! are stored once and referred to by id.
use crate::index_error::Result;
use rusqlite::{Connection, OptionalExtension};

/// One interning table's statements.
struct InternTable {
    select: &'static str,
    insert: &'static str,
}

const NAMES: InternTable = InternTable {
    select: "SELECT id FROM main.names WHERE name=?1",
    insert: "INSERT INTO main.names(name) VALUES(?1)",
};
const KINDS: InternTable = InternTable {
    select: "SELECT id FROM main.definition_kinds WHERE kind=?1",
    insert: "INSERT INTO main.definition_kinds(kind) VALUES(?1)",
};
const PROVENANCES: InternTable = InternTable {
    select: "SELECT id FROM main.provenances WHERE value=?1",
    insert: "INSERT INTO main.provenances(value) VALUES(?1)",
};

/// The id of an identifier, container, or module path, inserted when new.
pub(super) fn intern_name(conn: &Connection, name: &str) -> Result<i64> {
    intern(conn, &NAMES, name)
}

pub(super) fn intern_kind(conn: &Connection, kind: &str) -> Result<i64> {
    intern(conn, &KINDS, kind)
}

pub(super) fn intern_provenance(conn: &Connection, provenance: &str) -> Result<i64> {
    intern(conn, &PROVENANCES, provenance)
}

/// The id of a name some row already uses.
pub(super) fn known_name(conn: &Connection, name: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached(NAMES.select)?
        .query_row([name], |row| row.get(0))
        .optional()?)
}

fn intern(conn: &Connection, table: &InternTable, value: &str) -> Result<i64> {
    let known = conn
        .prepare_cached(table.select)?
        .query_row([value], |row| row.get(0))
        .optional()?;
    match known {
        Some(id) => Ok(id),
        None => Ok(conn.prepare_cached(table.insert)?.insert([value])?),
    }
}

/// Drops interned text no row uses. It scans every definition, so publications
/// run it only when they also compact the lexical documents.
pub(super) fn prune_interned(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "DELETE FROM main.names WHERE id NOT IN (
             SELECT name_id FROM main.definition_rows
             UNION SELECT container_id FROM main.definition_rows WHERE container_id IS NOT NULL
             UNION SELECT name_id FROM main.name_files
             UNION SELECT name_id FROM main.synthetic_occurrences);
         DELETE FROM main.provenances WHERE id NOT IN (
             SELECT provenance_id FROM main.occurrence_resolutions);",
    )?;
    Ok(())
}
