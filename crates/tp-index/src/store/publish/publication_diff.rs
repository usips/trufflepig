//! Plans a publication: pairs staged and live files by path and maps staged
//! definition ids into live files.
use crate::index_error::{IndexContext, Result};
use crate::store::definition_id::{definition_file, definition_id, definition_ordinal};
use rusqlite::{Connection, Row};
use std::collections::HashMap;

/// One `files` row of the live index.
pub(super) struct LiveFile {
    pub(super) id: i64,
    pub(super) revision: Option<String>,
    language: String,
    status: String,
    bytes: i64,
    stat: [Option<i64>; 5],
    pub(super) facts_id: Option<i64>,
}

/// One staged `files` row paired with its live counterpart by path.
pub(super) struct StagedFile {
    pub(super) id: i64,
    pub(super) path: String,
    pub(super) revision: Option<String>,
    pub(super) language: String,
    pub(super) status: String,
    pub(super) bytes: i64,
    pub(super) stat: [Option<i64>; 5],
    /// Bytes, extraction cache rows, and regions were staged for this file.
    pub(super) restaged: bool,
    /// The pass staged no facts for this file, because its rows cannot change.
    pub(super) standing: bool,
    /// The existing live id, or a fresh one for an added path.
    pub(super) live_id: i64,
    pub(super) previous: Option<LiveFile>,
}

impl StagedFile {
    /// Whether the live row already holds this file's columns.
    pub(super) fn row_unchanged(&self) -> bool {
        self.previous.as_ref().is_some_and(|live| {
            live.revision == self.revision
                && live.language == self.language
                && live.status == self.status
                && live.bytes == self.bytes
                && live.stat == self.stat
        })
    }

    /// Whether the live rows extracted from this file still stand.
    pub(super) fn facts_stand(&self) -> bool {
        self.standing
            || !self.restaged
                && self
                    .previous
                    .as_ref()
                    .is_some_and(|live| live.revision == self.revision && live.facts_id.is_some())
    }

    /// Whether resolvers may add definitions to this file: XenForo metadata is
    /// text, and only PHP and path rows are rewritten elsewhere.
    pub(super) fn takes_synthetic_definitions(&self) -> bool {
        !self.standing && self.language == "text" && self.revision.is_some()
    }
}

/// Staged files with their live counterparts, and live files no longer staged.
pub(super) struct PublicationDiff {
    pub(super) files: Vec<StagedFile>,
    pub(super) removed: Vec<LiveFile>,
    /// Live file ids by staged file id; staged ids are dense.
    live_ids: Vec<i64>,
}

impl PublicationDiff {
    /// Whether the live index held no files before this publication.
    pub(super) fn is_first_load(&self) -> bool {
        self.removed.is_empty() && self.files.iter().all(|file| file.previous.is_none())
    }

    /// Live rows of removed files and of files staged with their facts, whose
    /// shared blobs may have lost their last user.
    pub(super) fn superseded(&self) -> impl Iterator<Item = &LiveFile> {
        let staged = self.files.iter().filter(|file| !file.standing);
        staged
            .filter_map(|file| file.previous.as_ref())
            .chain(&self.removed)
    }

    /// The live id of a staged definition: its file changes, its ordinal stands.
    pub(super) fn live_definition(&self, staged: i64) -> Result<i64> {
        usize::try_from(definition_file(staged))
            .ok()
            .and_then(|file| self.live_ids.get(file))
            .filter(|live| **live != 0)
            .map(|live| definition_id(*live, definition_ordinal(staged)))
            .with_context(|| format!("staged definition {staged} belongs to no staged file"))
    }
}

pub(super) fn plan(conn: &Connection) -> Result<PublicationDiff> {
    let (files, removed) = pair_files(conn)?;
    let last = files.iter().map(|file| file.id).max().unwrap_or(0);
    let mut live_ids = vec![0; usize::try_from(last)? + 1];
    for file in &files {
        if let Some(slot) = live_ids.get_mut(usize::try_from(file.id)?) {
            *slot = file.live_id;
        }
    }
    Ok(PublicationDiff {
        files,
        removed,
        live_ids,
    })
}

fn pair_files(conn: &Connection) -> Result<(Vec<StagedFile>, Vec<LiveFile>)> {
    let mut live = HashMap::new();
    let mut statement = conn.prepare(
        "SELECT id,path,revision,language,status,bytes,stat_size,stat_mtime_ns,stat_ctime_ns,stat_inode,stat_device,facts_id FROM main.files",
    )?;
    let mut rows = statement.query([])?;
    let mut next_id = 1;
    while let Some(row) = rows.next()? {
        let file = LiveFile {
            id: row.get(0)?,
            revision: row.get(2)?,
            language: row.get(3)?,
            status: row.get(4)?,
            bytes: row.get(5)?,
            stat: stat_columns(row, 6)?,
            facts_id: row.get(11)?,
        };
        next_id = next_id.max(file.id + 1);
        live.insert(row.get::<_, String>(1)?, file);
    }
    let mut statement = conn.prepare(
        "SELECT f.id,f.path,f.revision,f.language,f.status,f.bytes,f.stat_size,f.stat_mtime_ns,f.stat_ctime_ns,
                f.stat_inode,f.stat_device,r.file_id IS NOT NULL,s.file_id IS NOT NULL
         FROM staged.files f LEFT JOIN staged.restaged r ON r.file_id=f.id
         LEFT JOIN staged.standing s ON s.file_id=f.id ORDER BY f.id",
    )?;
    let mut rows = statement.query([])?;
    let mut files = Vec::with_capacity(live.len() + 16);
    while let Some(row) = rows.next()? {
        let path: String = row.get(1)?;
        let previous = live.remove(&path);
        let live_id = match &previous {
            Some(previous) => previous.id,
            None => {
                next_id += 1;
                next_id - 1
            }
        };
        files.push(StagedFile {
            id: row.get(0)?,
            path,
            revision: row.get(2)?,
            language: row.get(3)?,
            status: row.get(4)?,
            bytes: row.get(5)?,
            stat: stat_columns(row, 6)?,
            restaged: row.get(11)?,
            standing: row.get(12)?,
            live_id,
            previous,
        });
    }
    Ok((files, live.into_values().collect()))
}

fn stat_columns(row: &Row<'_>, first: usize) -> rusqlite::Result<[Option<i64>; 5]> {
    Ok([
        row.get(first)?,
        row.get(first + 1)?,
        row.get(first + 2)?,
        row.get(first + 3)?,
        row.get(first + 4)?,
    ])
}
