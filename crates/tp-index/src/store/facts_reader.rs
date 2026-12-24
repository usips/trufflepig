//! Loads files' facts for queries. Facts that are missing or fail their checks
//! are extracted again from the stored contents, so a damaged row costs time
//! but never changes an answer; the next pass replaces it.
use super::contents::ContentReader;
use super::facts::{FactsView, encode_extraction};
use super::republish_request::report_damage;
use super::scan;
use crate::index_error::{IndexError, Result};
use rusqlite::{CachedStatement, Connection, OptionalExtension};

/// The columns of a `files` row that identify its facts.
#[derive(Debug)]
pub(super) struct FactsKey<'a> {
    pub(super) path: &'a str,
    pub(super) revision: &'a str,
    pub(super) facts_id: Option<i64>,
}

pub(super) struct FactsReader<'conn> {
    conn: &'conn Connection,
    select: CachedStatement<'conn>,
    stored: Vec<u8>,
}

impl<'conn> FactsReader<'conn> {
    pub(super) fn new(conn: &'conn Connection) -> Result<Self> {
        Ok(Self {
            conn,
            select: conn.prepare_cached("SELECT facts FROM extraction_cache WHERE id=?1")?,
            stored: Vec::new(),
        })
    }

    /// Runs `visit` on the file's facts. It runs again on fresh facts when the
    /// stored ones turn out unusable, so it must not keep partial results.
    pub(super) fn visit<T>(
        &mut self,
        key: &FactsKey<'_>,
        mut visit: impl FnMut(&FactsView<'_>) -> Result<T>,
    ) -> Result<T> {
        if self.load(key.facts_id)? {
            let visited = FactsView::parse(&self.stored)
                .map_err(IndexError::from)
                .and_then(|view| visit(&view));
            if !matches!(visited, Err(IndexError::Facts(_))) {
                return visited;
            }
        }
        report_damage(self.conn, key.revision);
        let fresh = self.extract_again(key)?;
        visit(&FactsView::parse(&fresh)?)
    }

    fn load(&mut self, facts_id: Option<i64>) -> Result<bool> {
        let Some(facts_id) = facts_id else {
            return Ok(false);
        };
        let stored = &mut self.stored;
        stored.clear();
        let found = self
            .select
            .query_row([facts_id], |row| {
                stored.extend_from_slice(row.get_ref(0)?.as_blob()?);
                Ok(())
            })
            .optional()?;
        Ok(found.is_some())
    }

    fn extract_again(&self, key: &FactsKey<'_>) -> Result<Vec<u8>> {
        let mut contents = ContentReader::new(self.conn)?;
        let mut extraction = tp_extract::extract(key.path, contents.read(key.revision)?);
        scan::limit_facts(&mut extraction);
        Ok(encode_extraction(&extraction))
    }
}
