//! Writes one file's definitions, relationships, and name postings into the live
//! schema, used by publication and by in-memory views of current files.
use super::definition_id::{MODULE_ORDINAL, definition_id, file_definitions};
use super::facts::{FactsError, FactsView};
use super::interning::{intern_kind, intern_name};
use crate::index_error::Result;
use rusqlite::{Connection, Row, params};
use tp_extract::{Extraction, RelationshipKind, SourceLanguage};

/// One definition by its position within a file.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct DefinitionRow {
    pub(super) ordinal: u32,
    pub(super) start: i64,
    pub(super) end: i64,
    pub(super) name: Box<str>,
    pub(super) kind: Box<str>,
    pub(super) container: Option<Box<str>>,
}

const _: () = assert!(size_of::<DefinitionRow>() <= 72);

/// The rows a file's own extraction defines, its module definition last.
pub(super) fn extracted_definitions(
    path: &str,
    length: usize,
    extraction: &Extraction,
) -> Vec<DefinitionRow> {
    let module = (extraction.language != SourceLanguage::Text).then(|| DefinitionRow {
        ordinal: MODULE_ORDINAL,
        start: 0,
        end: length as i64,
        name: path.into(),
        kind: "module".into(),
        container: None,
    });
    let extracted = (0..)
        .zip(&extraction.definitions)
        .map(|(ordinal, definition)| DefinitionRow {
            ordinal,
            start: i64::from(definition.start),
            end: i64::from(definition.end),
            name: definition.name.clone(),
            kind: definition.kind.as_str().into(),
            container: definition.container.clone(),
        });
    extracted.chain(module).collect()
}

/// Makes `file_id`'s stored definitions equal `wanted`, which is in ordinal
/// order, writing only rows that differ.
pub(super) fn write_definitions(
    conn: &Connection,
    file_id: i64,
    wanted: &[DefinitionRow],
) -> Result<()> {
    let stored = stored_definitions(conn, file_id)?;
    let mut stored = stored.iter().peekable();
    let delete = |ordinal: u32| -> Result<()> {
        conn.prepare_cached("DELETE FROM main.definition_rows WHERE id=?1")?
            .execute([definition_id(file_id, ordinal)])?;
        Ok(())
    };
    for row in wanted {
        while let Some(old) = stored.next_if(|old| old.ordinal < row.ordinal) {
            delete(old.ordinal)?;
        }
        match stored.next_if(|old| old.ordinal == row.ordinal) {
            Some(old) if old == row => {}
            // An unchanged name leaves the name index alone.
            Some(old)
                if (&old.name, &old.kind, &old.container)
                    == (&row.name, &row.kind, &row.container) =>
            {
                conn.prepare_cached(
                    "UPDATE main.definition_rows SET start=?2,length=?3 WHERE id=?1",
                )?
                .execute(params![
                    definition_id(file_id, row.ordinal),
                    row.start,
                    row.end - row.start
                ])?;
            }
            Some(_) => {
                delete(row.ordinal)?;
                insert_definition(conn, file_id, row)?;
            }
            None => insert_definition(conn, file_id, row)?,
        }
    }
    for old in stored {
        delete(old.ordinal)?;
    }
    Ok(())
}

fn insert_definition(conn: &Connection, file_id: i64, row: &DefinitionRow) -> Result<()> {
    let container = row.container.as_deref();
    conn.prepare_cached(
        "INSERT INTO main.definition_rows(id,name_id,kind_id,start,length,container_id) VALUES(?1,?2,?3,?4,?5,?6)",
    )?
    .execute(params![
        definition_id(file_id, row.ordinal),
        intern_name(conn, &row.name)?,
        intern_kind(conn, &row.kind)?,
        row.start,
        row.end - row.start,
        container.map(|name| intern_name(conn, name)).transpose()?
    ])?;
    Ok(())
}

fn stored_definitions(conn: &Connection, file_id: i64) -> Result<Vec<DefinitionRow>> {
    let range = file_definitions(file_id);
    let mut statement = conn.prepare_cached(
        "SELECT id-?1,start,\"end\",name,kind,container FROM main.definitions WHERE id BETWEEN ?1 AND ?2 ORDER BY id",
    )?;
    let rows = statement.query_map([range.start(), range.end()], |row| {
        Ok(DefinitionRow {
            ordinal: row.get(0)?,
            start: row.get(1)?,
            end: row.get(2)?,
            name: row.get(3)?,
            kind: row.get(4)?,
            container: row.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// One relationship that readers cannot take from a facts blob, so any but a call.
#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct RelationshipRow {
    pub(super) source: i64,
    pub(super) target: Option<i64>,
    pub(super) start: i64,
    pub(super) end: i64,
    pub(super) kind: Box<str>,
    pub(super) provenance: Box<str>,
}

const _: () = assert!(size_of::<RelationshipRow>() <= 72);

impl RelationshipRow {
    /// Reads `source,target,start,end,kind,provenance`.
    pub(super) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            source: row.get(0)?,
            target: row.get(1)?,
            start: row.get(2)?,
            end: row.get(3)?,
            kind: row.get(4)?,
            provenance: row.get(5)?,
        })
    }
}

/// The relationships of a file's own extraction that need rows.
pub(super) fn extracted_relationships(
    file_id: i64,
    extraction: &Extraction,
) -> Vec<RelationshipRow> {
    let count = extraction.definitions.len();
    let known = |index: u32| ((index as usize) < count).then(|| definition_id(file_id, index));
    extraction
        .relationships
        .iter()
        .filter(|relationship| relationship.kind != RelationshipKind::Calls)
        .filter_map(|relationship| {
            Some(RelationshipRow {
                source: known(relationship.source)?,
                target: relationship.target.and_then(|index| known(index.as_u32())),
                start: i64::from(relationship.evidence_start),
                end: i64::from(relationship.evidence_end),
                kind: relationship.kind.as_str().into(),
                provenance: relationship.provenance.as_str().into(),
            })
        })
        .collect()
}

/// Replaces `file_id`'s relationships unless they already equal `wanted`.
pub(super) fn write_relationships(
    conn: &Connection,
    file_id: i64,
    mut wanted: Vec<RelationshipRow>,
) -> Result<()> {
    let mut stored = conn
        .prepare_cached(
            "SELECT source,target,start,\"end\",kind,provenance FROM main.relationships WHERE file_id=?1",
        )?
        .query_map([file_id], RelationshipRow::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    wanted.sort_unstable();
    stored.sort_unstable();
    if wanted == stored {
        return Ok(());
    }
    conn.prepare_cached("DELETE FROM main.relationships WHERE file_id=?1")?
        .execute([file_id])?;
    let mut insert = conn.prepare_cached(
        "INSERT INTO main.relationships(source,target,kind,file_id,start,end,provenance) VALUES(?1,?2,?3,?4,?5,?6,?7)",
    )?;
    for row in &wanted {
        insert.execute(params![
            row.source,
            row.target,
            row.kind,
            file_id,
            row.start,
            row.end,
            row.provenance
        ])?;
    }
    Ok(())
}

/// The names of a file's occurrences, sorted.
pub(super) fn occurrence_names<'a>(
    view: &FactsView<'a>,
) -> std::result::Result<Vec<&'a str>, FactsError> {
    let strings = view.strings()?;
    let positions = view.occurrence_names()?;
    Ok(positions
        .into_iter()
        .filter_map(|position| strings.get(position as usize).copied())
        .collect())
}

/// Moves `file_id`'s name postings from the sorted `old` names to `new`.
pub(super) fn write_name_files(
    conn: &Connection,
    file_id: i64,
    old: &[&str],
    new: &[&str],
) -> Result<()> {
    for name in old.iter().filter(|name| new.binary_search(name).is_err()) {
        conn.prepare_cached(
            "DELETE FROM main.name_files WHERE file_id=?2 AND name_id=(SELECT id FROM main.names WHERE name=?1)",
        )?
        .execute(params![name, file_id])?;
    }
    for name in new.iter().filter(|name| old.binary_search(name).is_err()) {
        conn.prepare_cached(
            "INSERT OR IGNORE INTO main.name_files(name_id,file_id) VALUES(?1,?2)",
        )?
        .execute(params![intern_name(conn, name)?, file_id])?;
    }
    Ok(())
}
