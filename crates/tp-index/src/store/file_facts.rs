//! Reads one file's occurrences and call edges from its facts.
use super::definition_id::definition_id;
use super::facts::FactsView;
use super::facts_reader::{FactsKey, FactsReader};
use crate::index_error::Result;
use rusqlite::{Connection, OptionalExtension};
use tp_extract::RelationshipKind;

/// Runs `visit` on one file's facts; `None` for a file without contents.
fn visit_file<T>(
    conn: &Connection,
    file_id: i64,
    visit: impl FnMut(&FactsView<'_>) -> Result<T>,
) -> Result<Option<T>> {
    let mut statement = conn.prepare_cached(
        "SELECT path,revision,facts_id FROM files WHERE id=?1 AND revision IS NOT NULL",
    )?;
    let mut rows = statement.query([file_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let key = FactsKey {
        path: row.get_ref(0)?.as_str()?,
        revision: row.get_ref(1)?.as_str()?,
        facts_id: row.get(2)?,
    };
    FactsReader::new(conn)?.visit(&key, visit).map(Some)
}

/// One occurrence of any name in a file.
#[derive(Debug)]
pub struct FileOccurrence {
    pub name: Box<str>,
    pub role: Box<str>,
    pub start: u32,
    pub end: u32,
}

const _: () = assert!(size_of::<FileOccurrence>() <= 40);

/// Every occurrence of one file, in no particular order.
pub fn file_occurrences(conn: &Connection, file_id: i64) -> Result<Vec<FileOccurrence>> {
    let mut statement = conn.prepare_cached(
        "SELECT n.name,s.role,s.start,s.start+s.length FROM synthetic_occurrences s
         JOIN names n ON n.id=s.name_id WHERE s.file_id=?1",
    )?;
    let mut occurrences = statement
        .query_map([file_id], |row| {
            Ok(FileOccurrence {
                name: row.get(0)?,
                role: row.get(1)?,
                start: row.get(2)?,
                end: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let extracted = visit_file(conn, file_id, |view| Ok(view.to_extraction()?.occurrences))?;
    occurrences.extend(
        extracted
            .unwrap_or_default()
            .into_iter()
            .map(|row| FileOccurrence {
                name: row.name,
                role: row.role.as_str().into(),
                start: row.start,
                end: row.end,
            }),
    );
    Ok(occurrences)
}

/// A call from one definition, resolved when it names one in the same file.
#[derive(Debug)]
pub(crate) struct CallEdge {
    pub(crate) provenance: Box<str>,
    pub(crate) source: i64,
    pub(crate) target: Option<i64>,
    pub(crate) start: u32,
    pub(crate) end: u32,
}

const _: () = assert!(size_of::<CallEdge>() <= 48);

/// Calls made by, or resolved to, a definition of `path` that contains
/// `start..end`. Both ends of a resolved call lie in one file.
pub(crate) fn call_edges(
    conn: &Connection,
    path: &str,
    start: u32,
    end: u32,
) -> Result<Vec<CallEdge>> {
    let file: Option<i64> = conn
        .prepare_cached("SELECT id FROM files WHERE path=?1 AND revision IS NOT NULL")?
        .query_row([path], |row| row.get(0))
        .optional()?;
    let Some(file) = file else {
        return Ok(Vec::new());
    };
    let edges = visit_file(conn, file, |view| {
        let definitions = view.definitions()?;
        let contains = |index: u32| {
            definitions
                .get(index as usize)
                .is_some_and(|found| found.start <= start && end <= found.end)
        };
        let mut edges = Vec::new();
        for row in view.relationships()? {
            let target = row.target.map(tp_extract::DefIndex::as_u32);
            if row.kind == RelationshipKind::Calls
                && (contains(row.source) || target.is_some_and(contains))
            {
                edges.push(CallEdge {
                    provenance: view.relationship_provenance(&row)?.as_str().into(),
                    source: definition_id(file, row.source),
                    target: target.map(|index| definition_id(file, index)),
                    start: row.start,
                    end: row.end,
                });
            }
        }
        Ok(edges)
    })?;
    Ok(edges.unwrap_or_default())
}
