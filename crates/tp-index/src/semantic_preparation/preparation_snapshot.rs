//! Read-only SQLite snapshot helpers for semantic preparation.
//! Reads immutable regions in small windows so index writers are not blocked.

use super::{
    EmbeddingInput, PublishedGeneration, SNAPSHOT_WINDOW, classify_units, preparation_cache,
};
use crate::index_error::{IndexContext, Result};
use crate::store::{region_bodies::RegionBodies, region_keys::RegionKeys};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::{collections::HashSet, path::Path, time::Duration};
use tp_semantic::content_key;

pub(super) fn current_counts(
    index: &mut Connection,
    preparation: &preparation_cache::PreparationCache,
    generation: i64,
) -> Result<(i64, usize, usize, usize, usize)> {
    let mut offset = 0;
    let mut total = 0;
    let mut cached = 0;
    let mut missing = 0;
    let mut failures = 0;
    loop {
        let (observed, units) = snapshot_units(index, generation, offset)?;
        if observed != generation {
            return Ok((observed, 0, 0, 0, 0));
        }
        if units.is_empty() {
            break;
        }
        total += units.len();
        let cache_snapshot = preparation.snapshot()?;
        let (window_cached, window_missing, window_failures) =
            classify_units(preparation, &units, &cache_snapshot)?;
        cached += window_cached;
        missing += window_missing;
        failures += window_failures;
        offset += units.len();
    }
    Ok((generation, total, cached, missing, failures))
}

pub(super) fn snapshot_size(index: &mut Connection, expected: i64) -> Result<(i64, usize)> {
    let transaction = index.unchecked_transaction()?;
    let observed = read_generation(&transaction)?;
    let total: i64 = transaction.query_row(
        "SELECT count(*) FROM regions r JOIN files f ON f.id=r.file_id WHERE f.revision IS NOT NULL",
        [],
        |row| row.get(0),
    )?;
    transaction.commit()?;
    if observed != expected {
        return Ok((observed, 0));
    }
    Ok((observed, total.try_into().context("invalid region count")?))
}

pub(super) fn snapshot_units(
    index: &mut Connection,
    expected: i64,
    offset: usize,
) -> Result<(i64, Vec<EmbeddingInput>)> {
    let transaction = index.unchecked_transaction()?;
    let observed = read_generation(&transaction)?;
    let mut units = Vec::with_capacity(SNAPSHOT_WINDOW);
    if observed == expected {
        let mut statement = transaction.prepare(
            "SELECT f.revision,r.start,r.end FROM regions r JOIN files f ON f.id=r.file_id
             WHERE f.revision IS NOT NULL ORDER BY f.path,r.start,r.end,r.id
             LIMIT ?1 OFFSET ?2",
        )?;
        let mut bodies = RegionBodies::new(&transaction)?;
        let mut rows = statement.query(params![SNAPSHOT_WINDOW as i64, offset as i64])?;
        while let Some(row) = rows.next()? {
            let text = bodies.read(&row.get::<_, String>(0)?, row.get(1)?, row.get(2)?)?;
            units.push(EmbeddingInput {
                content_key: content_key(&text),
                token_count: estimate_tokens(&text),
                text,
            });
        }
    }
    transaction.commit()?;
    Ok((observed, units))
}

/// Every region's content key at `expected`; a build that stored them reads no text.
pub(super) fn snapshot_content_keys(
    index: &mut Connection,
    expected: i64,
    total: usize,
) -> Result<(i64, HashSet<String>)> {
    let transaction = index.unchecked_transaction()?;
    let observed = read_generation(&transaction)?;
    let mut keys = HashSet::with_capacity(total);
    if observed == expected {
        let mut region_keys = RegionKeys::new(&transaction)?;
        let mut statement = transaction.prepare(
            "SELECT r.content_key,f.revision,r.start,r.end FROM regions r
             JOIN files f ON f.id=r.file_id WHERE f.revision IS NOT NULL ORDER BY f.id",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let stored = row.get_ref(0)?.as_blob_or_null()?;
            let revision = row.get_ref(1)?.as_str()?;
            let key = region_keys.key(stored, revision, row.get(2)?, row.get(3)?)?;
            keys.insert(key.to_hex());
        }
    }
    transaction.commit()?;
    Ok((observed, keys))
}

/// Opens the published index read-only, so a request that arrives before the first
/// publication neither creates the file nor writes it back on close. `None` while
/// there is no generation to prepare, however far a writer has got creating it.
pub(super) fn open_index(root: &Path, cache: &Path) -> Result<Option<Connection>> {
    let root = root
        .canonicalize()
        .context("canonicalize preparation repository root")?;
    if !root.is_dir() {
        return Err(coded!(PreparationUnavailable, "repository root is not a directory").into());
    }
    let cache = cache.canonicalize().or_else(|_| {
        std::fs::create_dir_all(cache)?;
        cache.canonicalize()
    })?;
    if root.starts_with(&cache) {
        return Err(coded!(
            PreparationUnavailable,
            "cache must not contain repository root"
        )
        .into());
    }
    let database = cache.join("index.sqlite3");
    if !database.is_file() {
        return Ok(None);
    }
    let connection = Connection::open_with_flags(
        &database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::from_secs(10))?;
    let created: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')",
        [],
        |row| row.get(0),
    )?;
    if !created {
        return Ok(None);
    }
    let Some(stored_root) = meta_value(&connection, "root")? else {
        return Ok(None);
    };
    let expected_root = tp_kernel::path_codec::encode_path(&root);
    if stored_root != expected_root {
        return Err(coded!(
            PreparationCacheMismatch,
            "cache belongs to another repository root"
        )
        .into());
    }
    let published = meta_value(&connection, "index_epoch")?.is_some()
        && match meta_value(&connection, "generation")? {
            Some(generation) => generation.parse::<i64>()? > 0,
            None => false,
        };
    Ok(published.then_some(connection))
}

fn meta_value(connection: &Connection, key: &str) -> Result<Option<String>> {
    Ok(connection
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |row| {
            row.get(0)
        })
        .optional()?)
}

pub(super) fn read_generation(connection: &Connection) -> Result<i64> {
    Ok(connection
        .query_row("SELECT value FROM meta WHERE key='generation'", [], |row| {
            row.get::<_, String>(0)
        })?
        .parse()?)
}

/// Reads the epoch and generation in one statement so both name the same publication.
pub(super) fn read_published_generation(connection: &Connection) -> Result<PublishedGeneration> {
    let (index_epoch, generation) = connection.query_row(
        "SELECT (SELECT value FROM meta WHERE key='index_epoch'),
                (SELECT value FROM meta WHERE key='generation')",
        [],
        |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        },
    )?;
    Ok(PublishedGeneration {
        index_epoch: index_epoch.context("index epoch missing")?,
        generation: generation.context("index generation missing")?.parse()?,
    })
}

fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4).max(1)
}
