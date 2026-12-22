//! Interns the live index's candidate lists and provenances: millions of
//! occurrences share a few thousand distinct values.
use crate::index_error::{IndexContext, Result};
use rusqlite::{Connection, OptionalExtension};
use std::collections::HashMap;

pub(super) const EMPTY_CANDIDATES: &str = "[]";

/// Every interned value by id, loaded once so scanning occurrences needs no joins.
pub(super) struct InternedOccurrenceValues {
    candidate_sets: HashMap<i64, Box<str>>,
    provenances: HashMap<i64, Box<str>>,
}

impl InternedOccurrenceValues {
    pub(super) fn load(conn: &Connection) -> Result<Self> {
        Ok(Self {
            candidate_sets: load_values(conn, "SELECT id,ids FROM main.candidate_sets")?,
            provenances: load_values(conn, "SELECT id,value FROM main.provenances")?,
        })
    }

    pub(super) fn candidates(&self, id: Option<i64>) -> Result<&str> {
        id.map_or(Ok(EMPTY_CANDIDATES), |id| {
            self.candidate_sets
                .get(&id)
                .map(AsRef::as_ref)
                .with_context(|| format!("candidate set {id} is missing"))
        })
    }

    pub(super) fn provenance(&self, id: i64) -> Result<&str> {
        self.provenances
            .get(&id)
            .map(AsRef::as_ref)
            .with_context(|| format!("provenance {id} is missing"))
    }
}

fn load_values(conn: &Connection, query: &str) -> Result<HashMap<i64, Box<str>>> {
    let mut statement = conn.prepare(query)?;
    let values = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(values)
}

/// The id of a candidate list, inserted when new; `None` for an empty list.
pub(super) fn intern_candidates(tx: &Connection, candidates: &str) -> Result<Option<i64>> {
    if candidates == EMPTY_CANDIDATES {
        return Ok(None);
    }
    intern(
        tx,
        "SELECT id FROM main.candidate_sets WHERE ids=?1",
        "INSERT INTO main.candidate_sets(ids) VALUES(?1)",
        candidates,
    )
    .map(Some)
}

pub(super) fn intern_provenance(tx: &Connection, provenance: &str) -> Result<i64> {
    intern(
        tx,
        "SELECT id FROM main.provenances WHERE value=?1",
        "INSERT INTO main.provenances(value) VALUES(?1)",
        provenance,
    )
}

fn intern(tx: &Connection, select: &str, insert: &str, value: &str) -> Result<i64> {
    let known = tx
        .prepare_cached(select)?
        .query_row([value], |row| row.get(0))
        .optional()?;
    match known {
        Some(id) => Ok(id),
        None => Ok(tx.prepare_cached(insert)?.insert([value])?),
    }
}

/// Copies every staged occurrence, ids included, into an emptied live index.
pub(super) const REPLACE_OCCURRENCES: &str = "DELETE FROM main.candidate_sets; DELETE FROM main.provenances;
     INSERT INTO main.candidate_sets(ids) SELECT DISTINCT candidates FROM staged.occurrences WHERE candidates<>'[]';
     INSERT INTO main.provenances(value) SELECT DISTINCT provenance FROM staged.occurrences;
     INSERT INTO main.occurrences(id,file_id,name,start,end,role,target,candidate_set,provenance_id)
         SELECT s.id,s.file_id,s.name,s.start,s.end,s.role,s.target,
                (SELECT c.id FROM main.candidate_sets c WHERE c.ids=s.candidates),
                (SELECT p.id FROM main.provenances p WHERE p.value=s.provenance)
         FROM staged.occurrences s;";

/// Drops candidate lists no occurrence uses. It scans every occurrence, so
/// publications run it only when they also compact the lexical documents.
pub(super) fn prune_candidate_sets(tx: &Connection) -> Result<()> {
    tx.execute_batch(
        "DELETE FROM main.candidate_sets WHERE id NOT IN
             (SELECT candidate_set FROM main.occurrences WHERE candidate_set IS NOT NULL);",
    )?;
    Ok(())
}
