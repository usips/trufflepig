//! Publishes what resolvers derived: relationships other than calls,
//! occurrences they rewrote, and synthetic occurrences. A file's rows are
//! compared with the live ones and replaced only when they differ.
use super::publication_diff::{PublicationDiff, StagedFile};
use crate::index_error::{IndexContext, Result};
use crate::store::definition_id::definition_id;
use crate::store::facts::decode_extraction;
use crate::store::interning::{intern_name, intern_provenance};
use crate::store::live_facts::{RelationshipRow, write_relationships};
use crate::store::scan::write_candidates;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;
use tp_extract::{Occurrence, php_markers};

/// An occurrence whose target, candidates, or provenance a resolver changed.
#[derive(Debug, Eq, PartialEq)]
struct ResolutionRow {
    ordinal: u32,
    target: Option<i64>,
    candidates: Box<str>,
    provenance: Box<str>,
}

/// An occurrence a resolver added; ordinals follow the file's extracted ones.
#[derive(Debug, Eq, PartialEq)]
struct SyntheticRow {
    ordinal: u32,
    start: i64,
    length: i64,
    name: Box<str>,
    role: Box<str>,
}

#[derive(Debug, Default, Eq, PartialEq)]
struct ResolvedOccurrences {
    resolutions: Vec<ResolutionRow>,
    synthetic: Vec<SyntheticRow>,
}

pub(super) fn write(tx: &Connection, diff: &PublicationDiff) -> Result<()> {
    let staged = file_ids(tx, "SELECT DISTINCT file_id FROM staged.relationships")?;
    let live = file_ids(tx, "SELECT DISTINCT file_id FROM main.relationships")?;
    for file in diff.files.iter().filter(|file| !file.standing) {
        if staged.contains(&file.id) || live.contains(&file.live_id) {
            write_relationships(tx, file.live_id, staged_relationships(tx, diff, file)?)?;
        }
    }
    let staged = file_ids(tx, "SELECT DISTINCT file_id FROM staged.occurrences")?;
    let live = file_ids(
        tx,
        "SELECT DISTINCT file_id FROM main.occurrence_resolutions",
    )?;
    for file in diff.files.iter().filter(|file| !file.standing) {
        if !staged.contains(&file.id) && !live.contains(&file.live_id) {
            continue;
        }
        let wanted = staged_occurrences(tx, diff, file)?;
        if wanted != live_occurrences(tx, file.live_id)? {
            delete_occurrences(tx, file.live_id)?;
            insert_occurrences(tx, file.live_id, &wanted)?;
        }
    }
    Ok(())
}

/// Deletes every resolver row of a removed file.
pub(super) fn delete(tx: &Connection, file_id: i64) -> Result<()> {
    tx.prepare_cached("DELETE FROM main.relationships WHERE file_id=?1")?
        .execute([file_id])?;
    delete_occurrences(tx, file_id)
}

fn file_ids(tx: &Connection, query: &str) -> Result<HashSet<i64>> {
    let mut statement = tx.prepare(query)?;
    let ids = statement.query_map([], |row| row.get(0))?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

fn staged_relationships(
    tx: &Connection,
    diff: &PublicationDiff,
    file: &StagedFile,
) -> Result<Vec<RelationshipRow>> {
    let mut statement = tx.prepare_cached(
        "SELECT source,target,start,end,kind,provenance FROM staged.relationships WHERE file_id=?1 AND kind<>?2",
    )?;
    let mut rows = statement.query(params![file.id, php_markers::MARKER_KIND])?;
    let mut wanted = Vec::new();
    while let Some(row) = rows.next()? {
        let mut relationship = RelationshipRow::from_row(row)?;
        relationship.source = diff.live_definition(relationship.source)?;
        relationship.target = relationship
            .target
            .map(|target| diff.live_definition(target))
            .transpose()?;
        wanted.push(relationship);
    }
    Ok(wanted)
}

/// The staged occurrences that differ from the file's facts, in live ids.
fn staged_occurrences(
    tx: &Connection,
    diff: &PublicationDiff,
    file: &StagedFile,
) -> Result<ResolvedOccurrences> {
    let extracted = extracted_occurrences(tx, file)?;
    let mut statement = tx.prepare_cached(
        "SELECT ordinal,target,candidates,provenance,start,end-start,name,role
         FROM staged.occurrences WHERE file_id=?1 ORDER BY ordinal IS NULL,ordinal,id",
    )?;
    let mut rows = statement.query([file.id])?;
    let mut found = ResolvedOccurrences::default();
    let mut next_synthetic = u32::try_from(extracted.len())?;
    let mut raw_candidates = String::new();
    while let Some(row) = rows.next()? {
        let target: Option<i64> = row.get(1)?;
        let candidates = row.get_ref(2)?.as_str()?;
        let provenance = row.get_ref(3)?.as_str()?;
        let ordinal = match row.get::<_, Option<u32>>(0)? {
            Some(ordinal) => {
                let raw = extracted
                    .get(ordinal as usize)
                    .context("staged occurrence has no extracted counterpart")?;
                let ids = raw
                    .candidates
                    .iter()
                    .map(|&index| definition_id(file.id, index));
                write_candidates(ids, &mut raw_candidates);
                let raw_target = raw
                    .target
                    .map(|index| definition_id(file.id, index.as_u32()));
                if target == raw_target
                    && candidates == raw_candidates
                    && provenance == raw.provenance.as_str()
                {
                    continue;
                }
                ordinal
            }
            None => {
                found.synthetic.push(SyntheticRow {
                    ordinal: next_synthetic,
                    start: row.get(4)?,
                    length: row.get(5)?,
                    name: row.get(6)?,
                    role: row.get(7)?,
                });
                next_synthetic += 1;
                next_synthetic - 1
            }
        };
        found.resolutions.push(ResolutionRow {
            ordinal,
            target: target
                .map(|target| diff.live_definition(target))
                .transpose()?,
            candidates: live_candidates(diff, candidates)?,
            provenance: provenance.into(),
        });
    }
    Ok(found)
}

fn live_candidates(diff: &PublicationDiff, staged: &str) -> Result<Box<str>> {
    let ids = serde_json::from_str::<Vec<i64>>(staged)?
        .into_iter()
        .map(|id| diff.live_definition(id))
        .collect::<Result<Vec<_>>>()?;
    let mut translated = String::with_capacity(staged.len());
    write_candidates(ids.into_iter(), &mut translated);
    Ok(translated.into())
}

/// The file's occurrences as extracted, from the facts this pass published.
fn extracted_occurrences(tx: &Connection, file: &StagedFile) -> Result<Vec<Occurrence>> {
    let facts: Option<Vec<u8>> = tx
        .prepare_cached(
            "SELECT c.facts FROM main.files f JOIN main.extraction_cache c ON c.id=f.facts_id WHERE f.id=?1",
        )?
        .query_row([file.live_id], |row| row.get(0))
        .optional()?;
    facts.map_or(Ok(Vec::new()), |facts| {
        Ok(decode_extraction(&facts)?.occurrences)
    })
}

fn live_occurrences(tx: &Connection, file_id: i64) -> Result<ResolvedOccurrences> {
    let resolutions = tx
        .prepare_cached(
            "SELECT r.ordinal,r.target,r.candidates,p.value FROM main.occurrence_resolutions r
             JOIN main.provenances p ON p.id=r.provenance_id WHERE r.file_id=?1 ORDER BY r.ordinal",
        )?
        .query_map([file_id], |row| {
            Ok(ResolutionRow {
                ordinal: row.get(0)?,
                target: row.get(1)?,
                candidates: row.get(2)?,
                provenance: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let synthetic = tx
        .prepare_cached(
            "SELECT s.ordinal,s.start,s.length,n.name,s.role FROM main.synthetic_occurrences s
             JOIN main.names n ON n.id=s.name_id WHERE s.file_id=?1 ORDER BY s.ordinal",
        )?
        .query_map([file_id], |row| {
            Ok(SyntheticRow {
                ordinal: row.get(0)?,
                start: row.get(1)?,
                length: row.get(2)?,
                name: row.get(3)?,
                role: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ResolvedOccurrences {
        resolutions,
        synthetic,
    })
}

fn delete_occurrences(tx: &Connection, file_id: i64) -> Result<()> {
    tx.prepare_cached("DELETE FROM main.occurrence_resolutions WHERE file_id=?1")?
        .execute([file_id])?;
    tx.prepare_cached("DELETE FROM main.synthetic_occurrences WHERE file_id=?1")?
        .execute([file_id])?;
    Ok(())
}

fn insert_occurrences(tx: &Connection, file_id: i64, rows: &ResolvedOccurrences) -> Result<()> {
    for row in &rows.resolutions {
        tx.prepare_cached(
            "INSERT INTO main.occurrence_resolutions(file_id,ordinal,target,candidates,provenance_id) VALUES(?1,?2,?3,?4,?5)",
        )?
        .execute(params![
            file_id,
            row.ordinal,
            row.target,
            row.candidates,
            intern_provenance(tx, &row.provenance)?
        ])?;
    }
    for row in &rows.synthetic {
        tx.prepare_cached(
            "INSERT INTO main.synthetic_occurrences(file_id,ordinal,name_id,start,length,role) VALUES(?1,?2,?3,?4,?5,?6)",
        )?
        .execute(params![
            file_id,
            row.ordinal,
            intern_name(tx, &row.name)?,
            row.start,
            row.length,
            row.role
        ])?;
    }
    Ok(())
}
