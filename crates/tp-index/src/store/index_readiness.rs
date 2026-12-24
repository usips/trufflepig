//! Whether a cache's index can say which content its root uses. Data shared between
//! roots is deleted only while every one of them can.
use super::{Coverage, index_checkpoint::WRITER_LEASE_FILE, live_index, schema};
use crate::index_error::{IndexContext, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{fs, path::Path, time::Duration};

pub(crate) enum IndexReadiness {
    /// No writer ever opened an index here.
    NeverIndexed,
    /// The root's content is unknown: its index is missing, partial, of another
    /// schema, or unreadable.
    Incomplete(String),
    Complete(Box<CompleteIndex>),
}

/// A published index covering its whole root, on one read snapshot.
pub(crate) struct CompleteIndex {
    pub conn: Connection,
    /// Changes with every publication.
    pub publication: String,
}

pub(crate) fn index_readiness(cache: &Path) -> IndexReadiness {
    let index = cache.join(live_index::INDEX_NAME);
    if fs::metadata(&index).map_or(0, |index| index.len()) == 0 {
        // Removing an obsolete index leaves the writer lease file behind.
        return if cache.join(WRITER_LEASE_FILE).exists() {
            IndexReadiness::Incomplete("its index is missing".into())
        } else {
            IndexReadiness::NeverIndexed
        };
    }
    match open_complete(&index) {
        Ok(Ok(index)) => IndexReadiness::Complete(Box::new(index)),
        Ok(Err(reason)) => IndexReadiness::Incomplete(reason.into()),
        Err(error) => IndexReadiness::Incomplete(format!("its index is unreadable: {error}")),
    }
}

fn open_complete(index: &Path) -> Result<std::result::Result<CompleteIndex, &'static str>> {
    let conn = Connection::open_with_flags(
        index,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(1))?;
    conn.execute_batch("BEGIN")?;
    if live_index::stored_revision(&conn)? != schema::INDEX_SCHEMA_REVISION {
        return Ok(Err("its index has another schema"));
    }
    let meta = |key: &str| -> Result<Option<String>> {
        Ok(conn
            .query_row("SELECT value FROM meta WHERE key=?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    };
    let generation: i64 = meta("generation")?.context("index generation")?.parse()?;
    if generation <= 0 || meta("publication")?.is_none() {
        return Ok(Err("its index was never published"));
    }
    let coverage: Coverage = serde_json::from_str(&meta("coverage")?.context("index coverage")?)?;
    if coverage.indexed_files == 0 {
        return Ok(Err("its index is empty"));
    }
    if coverage.walk_failures > 0 {
        return Ok(Err("its last scan could not read every directory"));
    }
    let publication = format!("{}:{generation}", meta("index_epoch")?.unwrap_or_default());
    Ok(Ok(CompleteIndex { conn, publication }))
}
