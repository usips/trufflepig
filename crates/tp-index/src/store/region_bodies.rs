//! Region text, cut from `contents` because `regions` stores only spans.
use super::contents::ContentReader;
use crate::index_error::{IndexContext, Result};
use rusqlite::Connection;

/// Reads region text; callers visit a file's regions together, so each file's
/// bytes load once.
pub(crate) struct RegionBodies<'a> {
    contents: ContentReader<'a>,
}

impl<'a> RegionBodies<'a> {
    pub(crate) fn new(conn: &'a Connection) -> Result<Self> {
        Ok(Self {
            contents: ContentReader::new(conn)?,
        })
    }

    /// The text of `start..end` in `revision`, lossy exactly as it was indexed.
    pub(crate) fn read(&mut self, revision: &str, start: u32, end: u32) -> Result<String> {
        let region = self
            .contents
            .read(revision)?
            .get(start as usize..end as usize)
            .with_context(|| format!("region {start}..{end} is outside revision {revision}"))?;
        Ok(String::from_utf8_lossy(region).into_owned())
    }
}
