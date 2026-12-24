//! Moves the vectors of a per-root `embeddings.sqlite` into the store, because
//! computing them again takes GPU hours.
use super::{EmbeddingStore, VectorRow, store_file::keep};
use crate::{
    DIMENSIONS, INPUT_VERSION, MODEL_REVISION,
    content_identity::{ContentKey, MODEL_MANIFEST, NORMALIZATION},
    semantic_error::{Result, SemanticError},
    vector_codec,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::MetadataExt, path::Path, time::Duration};

pub const LEGACY_DATABASE: &str = "embeddings.sqlite";
const LEGACY_SCHEMA_VERSION: i64 = 2;
/// Rows per transaction, about 13 MB. Keys are random, so each transaction rewrites
/// most of the key index: small batches write several times the size of the vectors.
const MOVE_ROWS: usize = 4096;
/// Holds one transaction, which would otherwise spill to the log and be written twice.
const MOVE_CACHE: &str = "PRAGMA cache_size=-32768;";

/// What became of one per-root vector cache.
#[derive(Debug, PartialEq, Eq)]
pub enum LegacyImport {
    /// No such cache, or an emptied one.
    Absent,
    /// Every usable vector is durable in the store; `added` were new to it.
    Moved { added: u64 },
    /// The cache cannot be moved, or not completely, and must stay.
    Kept(String),
}

impl EmbeddingStore {
    /// Copies the vectors of `<cache>/embeddings.sqlite` and leaves that file alone.
    /// A file unchanged since an earlier import is not read again. A temporary
    /// obstacle, such as a full disk, is an error.
    pub fn import_legacy(&mut self, cache: &Path) -> Result<LegacyImport> {
        let path = cache.join(LEGACY_DATABASE);
        let Some(stamp) = stamp(&path)? else {
            return Ok(LegacyImport::Absent);
        };
        let source = path.to_string_lossy().into_owned();
        let earlier: Option<(String, Option<String>)> = self
            .db
            .query_row(
                "SELECT stamp,kept FROM imports WHERE source=?1",
                [&source],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((earlier, kept)) = earlier
            && earlier == stamp
        {
            return Ok(kept.map_or(LegacyImport::Moved { added: 0 }, LegacyImport::Kept));
        }
        self.db.execute_batch(MOVE_CACHE)?;
        let imported = self.copy_legacy(&path);
        self.db.execute_batch(super::store_file::WRITER_CACHE)?;
        let imported = imported?;
        if imported != LegacyImport::Absent {
            let kept = match &imported {
                LegacyImport::Kept(reason) => Some(reason.as_str()),
                _ => None,
            };
            // The caller deletes the source afterwards. Syncing the log with this commit
            // makes every earlier one durable too, without a sync for each batch, which
            // would slow every other reader of the disk.
            self.db.execute_batch("PRAGMA synchronous=FULL;")?;
            let recorded = self.db.execute(
                "INSERT OR REPLACE INTO imports VALUES(?1,?2,?3)",
                params![source, stamp, kept],
            );
            self.db.execute_batch("PRAGMA synchronous=NORMAL;")?;
            recorded?;
        }
        Ok(imported)
    }

    fn copy_legacy(&mut self, path: &Path) -> Result<LegacyImport> {
        let source = match open_legacy(path) {
            Ok(Some(source)) => source,
            Ok(None) => return Ok(LegacyImport::Absent),
            Err(error) if error.is_sqlite_damaged() => {
                return Ok(LegacyImport::Kept(format!("it is damaged: {error}")));
            }
            Err(error) => return Err(error),
        };
        let version: i64 = source.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != LEGACY_SCHEMA_VERSION {
            return Ok(LegacyImport::Kept(format!(
                "its layout {version} is not {LEGACY_SCHEMA_VERSION}"
            )));
        }
        let bytes = fs::metadata(path)?.len();
        if fs2::available_space(self.directory())? < bytes {
            return Err(SemanticError::msg(format!(
                "not enough free space to move the vectors of {}",
                path.display()
            )));
        }
        let (mut after, mut added) = (0, 0);
        loop {
            let (rows, last) = match read_batch(&source, after) {
                Ok(batch) => batch,
                Err(error) if error.is_sqlite_damaged() => {
                    return Ok(LegacyImport::Kept(format!(
                        "it is damaged after row {after}; {added} vectors were copied"
                    )));
                }
                Err(error) => return Err(error),
            };
            let Some(last) = last else {
                return Ok(LegacyImport::Moved { added });
            };
            after = last;
            match keep(&mut self.db, &rows) {
                Ok(kept) => added += kept,
                Err(error) if error.is_sqlite_full() => {
                    return Ok(LegacyImport::Kept(format!(
                        "the store is full; {added} vectors were copied"
                    )));
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// Identifies the file's content without reading it.
fn stamp(path: &Path) -> Result<Option<String>> {
    let mut stamp = String::new();
    for suffix in ["", "-wal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match fs::metadata(&name) {
            Ok(file) => {
                stamp.push_str(&format!(
                    "{}:{}.{};",
                    file.len(),
                    file.mtime(),
                    file.mtime_nsec()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if suffix.is_empty() {
                    return Ok(None);
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Some(stamp))
}

/// `None` for a database without vectors, such as one emptied after its import.
pub(crate) fn open_legacy(path: &Path) -> Result<Option<Connection>> {
    let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    source.busy_timeout(Duration::from_secs(10))?;
    let tables: i64 = source.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table'
         AND name IN ('embeddings','embedding_provenance')",
        [],
        |row| row.get(0),
    )?;
    Ok((tables == 2).then_some(source))
}

/// Usable rows after `after`, and the last row id read; vectors of another model or
/// input version, and invalid ones, are left out because no current key names them.
fn read_batch(source: &Connection, after: i64) -> Result<(Vec<VectorRow>, Option<i64>)> {
    let mut statement = source.prepare_cached(
        "SELECT e.rowid,e.key,e.vector,
                p.model_revision=?3 AND p.input_version=?4 AND p.dimensions=?5
                AND p.normalization=?6 AND p.manifest_digest=?7
         FROM embeddings e NOT INDEXED LEFT JOIN embedding_provenance p ON p.key=e.key
         WHERE e.rowid>?1 ORDER BY e.rowid LIMIT ?2",
    )?;
    let mut rows = statement.query(params![
        after,
        MOVE_ROWS as i64,
        MODEL_REVISION,
        INPUT_VERSION,
        DIMENSIONS as i64,
        NORMALIZATION,
        format!("{:x}", Sha256::digest(MODEL_MANIFEST)),
    ])?;
    let mut batch = Vec::with_capacity(MOVE_ROWS);
    let mut last = None;
    while let Some(row) = rows.next()? {
        last = Some(row.get(0)?);
        if row.get::<_, Option<bool>>(3)? != Some(true) {
            continue;
        }
        let key = row.get_ref(1)?.as_str().ok().map(ContentKey::parse);
        let vector = row
            .get_ref(2)?
            .as_blob()
            .ok()
            .and_then(vector_codec::decode);
        if let (Some(Ok(key)), Some(vector)) = (key, vector) {
            batch.push((key, vector_codec::encode(&vector)?));
        }
    }
    Ok((batch, last))
}
