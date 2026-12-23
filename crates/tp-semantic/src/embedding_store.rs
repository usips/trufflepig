//! Source vectors shared by every checkout of one Git repository, keyed by content.
//! Readers open a snapshot without a lock; writers add rows in short transactions.
//! A row is deleted only by [`EmbeddingStore::collect`]. A damaged file is set aside
//! by creating the next numbered one, so two files never share a WAL path.

mod collection;
mod legacy_import;
mod location;
mod snapshot;
mod store_file;

pub use collection::{COLLECTION_INTERVAL_SECONDS, Collected, UNUSED_GRACE_SECONDS};
pub(crate) use legacy_import::open_legacy;
pub use legacy_import::{LEGACY_DATABASE, LegacyImport};
pub use location::StoreLocation;
pub use snapshot::EmbeddingSnapshot;

use crate::{
    Embedding,
    content_identity::ContentKey,
    semantic_error::Result,
    vector_codec::{VECTOR_BYTES, encode},
};
use rusqlite::{Connection, params};
use std::path::Path;
use store_file::StoreFile;

/// Rows per write transaction, so other writers wait for at most about 1 MB.
const BATCH_ROWS: usize = 256;

type VectorRow = (ContentKey, Box<[u8; VECTOR_BYTES]>);

/// A writer on a repository's current store file.
pub struct EmbeddingStore {
    location: StoreLocation,
    file: StoreFile,
    db: Connection,
}

impl EmbeddingStore {
    /// Opens the store for writing, creating it, and replacing a file that a reader
    /// reported as damaged and that fails its check.
    pub fn open(location: &StoreLocation) -> Result<Self> {
        location.create()?;
        let (file, db) = store_file::open_current(location.directory())?;
        Ok(Self {
            location: location.clone(),
            file,
            db,
        })
    }

    /// Whether `location` holds a store file, without creating one.
    pub fn exists(location: &StoreLocation) -> Result<bool> {
        Ok(store_file::current(location.directory())?.is_some())
    }

    pub fn directory(&self) -> &Path {
        self.location.directory()
    }

    /// Adds or replaces vectors. Rows that no longer fit the size budget are left
    /// out, which preparation reports as missing capacity.
    pub fn put_many<'a>(
        &mut self,
        entries: impl IntoIterator<Item = (&'a str, &'a Embedding)>,
    ) -> Result<()> {
        let rows = entries
            .into_iter()
            .map(|(key, vector)| Ok((ContentKey::parse(key)?, encode(vector)?)))
            .collect::<Result<Vec<VectorRow>>>()?;
        match self.write(&rows) {
            Err(error) if error.is_sqlite_damaged() => {
                self.replace_damaged()?;
                self.write(&rows)
            }
            written => written,
        }
    }

    fn write(&mut self, rows: &[VectorRow]) -> Result<()> {
        for batch in rows.chunks(BATCH_ROWS) {
            // Callers write only keys whose stored vector is missing or invalid.
            match insert(
                &mut self.db,
                "INSERT INTO vectors(key,vector) VALUES(?1,?2)
                 ON CONFLICT(key) DO UPDATE SET vector=excluded.vector",
                batch,
            ) {
                Err(error) if error.is_sqlite_full() => return Ok(()),
                written => written?,
            };
        }
        Ok(())
    }

    /// Sets the current file aside and continues on a new one holding every vector
    /// that could still be read.
    fn replace_damaged(&mut self) -> Result<()> {
        store_file::set_aside(self.directory(), self.file.number)?;
        let (file, db) = store_file::open_current(self.location.directory())?;
        self.file = file;
        self.db = db;
        Ok(())
    }
}

/// Runs `statement` for each row in one transaction and returns the rows it changed.
fn insert(db: &mut Connection, statement: &str, rows: &[VectorRow]) -> Result<u64> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut changed = 0;
    {
        let mut insert = tx.prepare_cached(statement)?;
        for (key, vector) in rows {
            changed += insert.execute(params![key.as_bytes(), vector.as_slice()])? as u64;
        }
    }
    tx.commit()?;
    Ok(changed)
}

#[cfg(test)]
mod tests;
