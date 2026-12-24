//! Vectors of recent queries. They match no source region, so each cache directory
//! keeps its own bounded set apart from the shared store.
use crate::{
    Embedding,
    content_identity::ContentKey,
    embedding_store::LEGACY_DATABASE,
    semantic_error::Result,
    vector_codec::{decode, encode},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::{fs, path::Path, time::Duration};

const DATABASE: &str = "query-vectors.sqlite3";
/// About 7 MB of vectors.
const MAX_QUERIES: i64 = 2048;

struct RecordedQuery {
    /// Position in the order of use, whose newest entry is `latest`.
    used: i64,
    vector: Option<Embedding>,
    latest: i64,
}

/// The vector of a query answered before. A locked or missing cache is an error the
/// caller treats as a miss.
pub fn get(directory: &Path, key: &str) -> Result<Option<Embedding>> {
    let db =
        Connection::open_with_flags(directory.join(DATABASE), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::ZERO)?;
    let key = ContentKey::parse(key)?;
    let row = db
        .query_row(
            "SELECT used,vector,(SELECT max(used) FROM vectors) FROM vectors WHERE key=?1",
            [key.as_bytes()],
            |row| {
                Ok(RecordedQuery {
                    used: row.get(0)?,
                    vector: row.get_ref(1)?.as_blob().ok().and_then(decode),
                    latest: row.get(2)?,
                })
            },
        )
        .optional()?;
    let Some(RecordedQuery {
        used,
        vector,
        latest,
    }) = row
    else {
        return Ok(None);
    };
    // Moving an entry only once it aged halfway to eviction keeps repeated queries
    // from writing. Losing the move to a locked cache costs one inference at most.
    if vector.is_some() && latest - used >= MAX_QUERIES / 2 {
        let _ = touch(directory, &key);
    }
    Ok(vector)
}

fn touch(directory: &Path, key: &ContentKey) -> Result<()> {
    open_writer(directory)?.execute(
        "UPDATE vectors SET used=(SELECT max(used)+1 FROM vectors) WHERE key=?1",
        [key.as_bytes()],
    )?;
    Ok(())
}

/// Stores a query's vector and drops the least recently used beyond the bound.
/// Returns promptly when another process holds the write lock.
pub fn put(directory: &Path, key: &str, vector: &Embedding) -> Result<()> {
    put_all(
        &mut open_writer(directory)?,
        [(ContentKey::parse(key)?, vector)],
    )
}

fn put_all<'a>(
    db: &mut Connection,
    entries: impl IntoIterator<Item = (ContentKey, &'a Embedding)>,
) -> Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for (key, vector) in entries {
        tx.execute(
            "INSERT OR REPLACE INTO vectors(key,vector,used)
             VALUES(?1,?2,(SELECT coalesce(max(used),0)+1 FROM vectors))",
            params![key.as_bytes(), encode(vector)?.as_slice()],
        )?;
    }
    tx.execute(
        "DELETE FROM vectors WHERE used <=
           (SELECT used FROM vectors ORDER BY used DESC LIMIT 1 OFFSET ?1)",
        [MAX_QUERIES],
    )?;
    Ok(tx.commit()?)
}

fn open_writer(directory: &Path) -> Result<Connection> {
    fs::create_dir_all(directory)?;
    let path = directory.join(DATABASE);
    match initialize(&path) {
        // Losing recent queries costs one inference each, so a damaged file is only
        // emptied, in place because other processes may have it open.
        Err(error) if error.is_sqlite_damaged() => {
            tp_runtime::sqlite_file::empty_in_place(&path)?;
            initialize(&path)
        }
        opened => opened,
    }
}

fn initialize(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch(
        "PRAGMA page_size=16384; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
         CREATE TABLE IF NOT EXISTS vectors(
             id INTEGER PRIMARY KEY,key BLOB UNIQUE NOT NULL,vector BLOB NOT NULL,used INTEGER NOT NULL);
         CREATE INDEX IF NOT EXISTS vector_use ON vectors(used);",
    )?;
    Ok(db)
}

/// Takes the most recent queries out of an older build's workspace cache, which held
/// nothing but query vectors. Returns whether there was one; the file stays.
pub fn adopt_legacy_queries(directory: &Path) -> Result<bool> {
    let path = directory.join(LEGACY_DATABASE);
    if !path.is_file() {
        return Ok(false);
    }
    let Some(source) = crate::embedding_store::open_legacy(&path)? else {
        return Ok(false);
    };
    let mut statement =
        source.prepare("SELECT key,vector FROM embeddings ORDER BY touched DESC LIMIT ?1")?;
    let mut recent = statement
        .query_map([MAX_QUERIES], |row| {
            let key = row.get_ref(0)?.as_str().ok().map(ContentKey::parse);
            let vector = row.get_ref(1)?.as_blob().ok().and_then(decode);
            Ok(key.and_then(std::result::Result::ok).zip(vector))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    recent.reverse();
    let mut db = open_writer(directory)?;
    put_all(
        &mut db,
        recent.iter().flatten().map(|(key, vector)| (*key, vector)),
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests;
