//! Content keys stored with regions, so matching vectors reads no source text
//! ([region keys](../../docs/index-layout-contract.md#region-keys)).
//! A key also covers the embedding model and its input contract, whose identity
//! is the `region_key_contract` meta value.
use super::region_bodies::RegionBodies;
use crate::index_error::Result;
use rusqlite::{Connection, OptionalExtension, params};
use tp_semantic::{ContentKey, key_contract};

const CONTRACT: &str = "region_key_contract";

/// Reads region keys, computing from the text those that are missing or were
/// stored under another contract.
pub(crate) struct RegionKeys<'conn> {
    stored_stand: bool,
    bodies: RegionBodies<'conn>,
}

impl<'conn> RegionKeys<'conn> {
    pub(crate) fn new(conn: &'conn Connection) -> Result<Self> {
        Ok(Self {
            stored_stand: stored_contract(conn)?.is_some_and(|stored| stored == key_contract()),
            bodies: RegionBodies::new(conn)?,
        })
    }

    /// The key of `start..end` in `revision`, whose `regions.content_key` is `stored`.
    pub(crate) fn key(
        &mut self,
        stored: Option<&[u8]>,
        revision: &str,
        start: u32,
        end: u32,
    ) -> Result<ContentKey> {
        let stored = stored.filter(|_| self.stored_stand);
        match stored.and_then(ContentKey::from_bytes) {
            Some(key) => Ok(key),
            None => Ok(ContentKey::of(&self.bodies.read(revision, start, end)?)),
        }
    }
}

fn stored_contract(conn: &Connection) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key=?1", [CONTRACT], |row| {
            row.get(0)
        })
        .optional()?)
}

/// Records that every stored key follows this build's contract.
pub(super) fn record_contract(conn: &Connection) -> Result<()> {
    conn.execute(
        "INSERT INTO meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![CONTRACT, key_contract()],
    )?;
    Ok(())
}

/// Recomputes every key in place when another contract, or a build without
/// vectors, stored them. Text, spans, and the generation stay as they are.
pub(super) fn refresh(conn: &Connection) -> Result<()> {
    if stored_contract(conn)?.is_some_and(|stored| stored == key_contract()) {
        return Ok(());
    }
    let transaction = conn.unchecked_transaction()?;
    {
        let mut bodies = RegionBodies::new(&transaction)?;
        let mut update = transaction.prepare("UPDATE regions SET content_key=?2 WHERE id=?1")?;
        let mut statement = transaction.prepare(
            "SELECT r.id,f.revision,r.start,r.end FROM files f JOIN regions r ON r.file_id=f.id
             WHERE f.revision IS NOT NULL ORDER BY f.id,r.id",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let revision = row.get_ref(1)?.as_str()?;
            let text = bodies.read(revision, row.get(2)?, row.get(3)?)?;
            update.execute(params![
                row.get::<_, i64>(0)?,
                ContentKey::of(&text).as_bytes()
            ])?;
        }
    }
    record_contract(&transaction)?;
    Ok(transaction.commit()?)
}

#[cfg(test)]
mod tests;
