//! Region text, cut from `contents` because `regions` stores only spans.
use crate::index_error::{IndexContext, Result};
use rusqlite::{Connection, OptionalExtension, Statement};

/// Reads region text, keeping the last revision's bytes; callers visit a file's
/// regions together, so each file's bytes load once.
pub(crate) struct RegionBodies<'a> {
    select: Statement<'a>,
    revision: String,
    bytes: Vec<u8>,
}

impl<'a> RegionBodies<'a> {
    pub(crate) fn new(conn: &'a Connection) -> Result<Self> {
        Ok(Self {
            select: conn.prepare("SELECT bytes FROM contents WHERE revision=?1")?,
            revision: String::new(),
            bytes: Vec::new(),
        })
    }

    /// The text of `start..end` in `revision`, lossy exactly as it was indexed.
    pub(crate) fn read(&mut self, revision: &str, start: u32, end: u32) -> Result<String> {
        if self.revision != revision {
            self.bytes = self
                .select
                .query_row([revision], |row| row.get(0))
                .optional()?
                .with_context(|| format!("published contents missing for revision {revision}"))?;
            revision.clone_into(&mut self.revision);
        }
        let region = self
            .bytes
            .get(start as usize..end as usize)
            .with_context(|| format!("region {start}..{end} is outside revision {revision}"))?;
        Ok(String::from_utf8_lossy(region).into_owned())
    }
}
