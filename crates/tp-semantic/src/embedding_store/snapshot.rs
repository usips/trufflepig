//! Lock-free reads of a store on one SQLite snapshot.
use super::{StoreLocation, store_file};
use crate::{
    Embedding,
    content_identity::ContentKey,
    semantic_error::{Result, SemanticError},
    vector_codec,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{cell::Cell, path::PathBuf, time::Duration};

/// A read transaction on the current store file. A store that does not exist yet
/// answers every key as missing.
pub struct EmbeddingSnapshot {
    directory: PathBuf,
    db: Option<Connection>,
    invalid: Cell<u64>,
}

impl EmbeddingSnapshot {
    /// Opens without waiting for a writer. Damage is reported for a writer to repair.
    pub fn open(location: &StoreLocation) -> Result<Self> {
        let directory = location.directory();
        // Two repairs in a row can remove the file between listing and opening it.
        let db = match connect(location) {
            Err(error) if !error.is_sqlite_damaged() => connect(location),
            opened => opened,
        };
        Ok(Self {
            directory: directory.to_owned(),
            db: db.inspect_err(|error| report_damage(location.directory(), error))?,
            invalid: Cell::new(0),
        })
    }

    pub fn get(&self, key: &str) -> Result<Option<Embedding>> {
        let Some(db) = &self.db else {
            return Ok(None);
        };
        let key = ContentKey::parse(key)?;
        let read = || -> Result<Option<Embedding>> {
            let mut statement = db.prepare_cached("SELECT vector FROM vectors WHERE key=?1")?;
            let mut rows = statement.query([key.as_bytes()])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let vector = row
                .get_ref(0)?
                .as_blob()
                .ok()
                .and_then(vector_codec::decode);
            if vector.is_none() {
                self.invalid.set(self.invalid.get() + 1);
            }
            Ok(vector)
        };
        read().inspect_err(|error| report_damage(&self.directory, error))
    }

    /// Stored rows met so far that are not valid vectors.
    pub fn invalid_vectors(&self) -> u64 {
        self.invalid.get()
    }

    /// Identity of the store read, `None` before it exists.
    pub fn store_id(&self) -> Result<Option<String>> {
        self.db.as_ref().map(store_file::identity).transpose()
    }

    /// The first `limit` stored vectors, and whether each is valid.
    pub fn sample(&self, limit: u32) -> Result<Vec<bool>> {
        let Some(db) = &self.db else {
            return Ok(Vec::new());
        };
        let mut statement = db.prepare("SELECT vector FROM vectors ORDER BY id LIMIT ?1")?;
        let valid = statement
            .query_map([limit], |row| {
                Ok(row
                    .get_ref(0)?
                    .as_blob()
                    .is_ok_and(|bytes| vector_codec::decode(bytes).is_some()))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(valid)
    }
}

fn connect(location: &StoreLocation) -> Result<Option<Connection>> {
    let Some(file) = store_file::current(location.directory())? else {
        return Ok(None);
    };
    let db = Connection::open_with_flags(&file.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::ZERO)?;
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != store_file::SCHEMA_VERSION {
        return Err(coded!(SemanticCacheUnavailable, "vector store schema is not ready").into());
    }
    // A deferred transaction takes its snapshot on the first read.
    db.execute_batch("PRAGMA query_only=ON; PRAGMA cache_size=-2048; BEGIN;")?;
    db.query_row("SELECT 1 FROM vectors LIMIT 1", [], |_| Ok(()))
        .optional()?;
    Ok(Some(db))
}

fn report_damage(directory: &std::path::Path, error: &SemanticError) {
    if error.is_sqlite_damaged() {
        store_file::mark_suspect(directory);
    }
}
