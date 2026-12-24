//! The writer's `index.sqlite3`: pragmas, schema revision, corruption
//! quarantine, and space reclamation after publication. The index is a
//! rebuildable cache, so another revision or a corrupt file is replaced, never
//! migrated ([storage contract](../../docs/index-storage-contract.md)).
mod quarantine;
mod space_reclamation;

pub(crate) use space_reclamation::keep_wal_on_close;
pub(super) use space_reclamation::{reclaim_after_publish, reclaim_leftover_wal};

use super::{cache_access, index_deadline, publish, schema};
use crate::index_error::{IndexError, Result};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::path::Path;
use tp_kernel::path_codec::encode_path;
use tp_runtime::query_deadline::QueryDeadline;

use quarantine::quarantine_unless_leased;
pub(super) use quarantine::{WriterLease, quarantine, remove_if_present, try_writer_lease};

pub(super) const INDEX_NAME: &str = "index.sqlite3";
/// The most recent corrupt index, kept for inspection; each quarantine replaces it.
const QUARANTINE_NAME: &str = "index.corrupt.sqlite3";
/// Auto-vacuum applies only before an empty file's first write, so it precedes WAL.
/// Nothing in an empty file needs protecting, so creating the index never syncs;
/// the checkpoint after the first publication syncs the whole file. A power loss
/// before that leaves at worst a corrupt file, which [`open`] replaces.
const CREATION_PRAGMAS: &str = "PRAGMA synchronous=OFF; PRAGMA auto_vacuum=INCREMENTAL;
     PRAGMA journal_mode=WAL;";
/// Settings of this connection only: sync, the writer page cache, and the WAL
/// size kept after a checkpoint resets it. None of them writes the file.
const WRITER_PRAGMAS: &str = "PRAGMA synchronous=NORMAL; PRAGMA cache_size=-8192;
     PRAGMA foreign_keys=ON; PRAGMA journal_size_limit=67108864;";
const AUTO_VACUUM_INCREMENTAL: i64 = 2;

/// Opens and initializes the writer connection. A corrupt index is quarantined
/// and recreated once when no other writer holds the lease.
pub(super) fn open(
    cache: &Path,
    root: &Path,
    deadline: Option<&QueryDeadline>,
) -> Result<Connection> {
    match open_initialized(cache, root, deadline) {
        Err(error) if is_index_corrupt(&error) && quarantine_unless_leased(cache)? => {
            open_initialized(cache, root, deadline)
        }
        opened => opened,
    }
}

/// Opens and initializes the writer connection without corruption recovery.
pub(super) fn open_initialized(
    cache: &Path,
    root: &Path,
    deadline: Option<&QueryDeadline>,
) -> Result<Connection> {
    let mut conn = Connection::open(cache.join(INDEX_NAME))
        .map_err(|error| cache_access::index_cache_unavailable(cache, error.into()))?;
    let initialized = initialize(&mut conn, cache, root, deadline);
    let initialized = match deadline {
        Some(_) => match (initialized, index_deadline::clear(&mut conn)) {
            (Err(primary), _) => Err(primary),
            (Ok(()), Err(cleanup)) => Err(cleanup),
            (Ok(()), Ok(())) => Ok(()),
        },
        None => initialized,
    };
    initialized.map_err(|error| {
        let error = cache_access::index_cache_unavailable(cache, error);
        match deadline {
            Some(deadline) => index_deadline::classify(deadline, error),
            None => error,
        }
    })?;
    Ok(conn)
}

fn initialize(
    conn: &mut Connection,
    cache: &Path,
    root: &Path,
    deadline: Option<&QueryDeadline>,
) -> Result<()> {
    match deadline {
        Some(deadline) => index_deadline::install(conn, deadline)?,
        None => conn.busy_timeout(index_deadline::SQLITE_DEFAULT_BUSY_TIMEOUT)?,
    }
    keep_wal_on_close(conn)?;
    conn.execute_batch(WRITER_PRAGMAS)?;
    if !is_initialized(conn)? {
        let replaces_tables = holds_schema(conn)?;
        conn.execute_batch(CREATION_PRAGMAS)?;
        if replaces_tables {
            // Pages of the old tables would stay readable after a partial write.
            conn.execute_batch(WRITER_PRAGMAS)?;
        }
        create_identified(conn, cache, root)?;
        conn.execute_batch(WRITER_PRAGMAS)?;
    }
    let stored_root = meta_value(conn, "root")?;
    let encoded_root = encode_path(root);
    IndexError::ensure(
        stored_root
            .as_ref()
            .is_none_or(|stored| stored == &encoded_root),
        "cache belongs to another repository root",
    )?;
    if stored_root.is_none() {
        conn.execute(
            "INSERT OR IGNORE INTO meta(key,value) VALUES('root',?1)",
            [&encoded_root],
        )?;
    }
    if let Some(deadline) = deadline {
        index_deadline::check(deadline)?;
    }
    Ok(())
}

/// Whether this build's writer finished creating the index. Such an index opens
/// without a write, so opening never waits for a publication's write lock.
fn is_initialized(conn: &Connection) -> Result<bool> {
    let journal: String = conn.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    let auto_vacuum: i64 = conn.pragma_query_value(None, "auto_vacuum", |row| row.get(0))?;
    Ok(journal == "wal"
        && auto_vacuum == AUTO_VACUUM_INCREMENTAL
        && stored_revision(conn)? == schema::INDEX_SCHEMA_REVISION
        && meta_value(conn, "index_epoch")?.is_some())
}

fn meta_value(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |row| {
            row.get(0)
        })
        .optional()?)
}

/// Creates the schema, epoch and root in one transaction. A database stamped with another
/// revision is emptied first, only while the writer lease is free so no pass
/// of another writer loses its tables; concurrent openers re-check under lock.
fn create_identified(conn: &Connection, cache: &Path, root: &Path) -> Result<()> {
    if stored_revision(conn)? != schema::INDEX_SCHEMA_REVISION {
        prepare_empty(conn, cache)?;
    }
    let transaction = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if stored_revision(&transaction)? != schema::INDEX_SCHEMA_REVISION {
        create_fresh(&transaction)?;
    }
    transaction.execute(
        "INSERT OR IGNORE INTO meta(key,value) VALUES('index_epoch',?1),('root',?2)",
        [uuid::Uuid::new_v4().to_string(), encode_path(root)],
    )?;
    transaction.commit()?;
    Ok(())
}

/// Discards the tables of another revision and enables incremental auto-vacuum.
fn prepare_empty(conn: &Connection, cache: &Path) -> Result<()> {
    if holds_schema(conn)? {
        let Some(_lease) = try_writer_lease(cache)? else {
            return Err(coded!(
                IndexWarming,
                "index schema revision differs and another writer holds the lease"
            )
            .into());
        };
        discard_tables(conn)?;
    }
    enable_incremental_vacuum(conn)
}

/// Creates every table and stamps the revision; the caller opens the transaction.
pub(super) fn create_fresh(conn: &Connection) -> Result<()> {
    schema::create_live(conn)?;
    publish::create_journal(conn)?;
    conn.pragma_update(None, "user_version", schema::INDEX_SCHEMA_REVISION)?;
    Ok(())
}

pub(super) fn stored_revision(conn: &Connection) -> Result<i64> {
    Ok(conn.pragma_query_value(None, "user_version", |row| row.get(0))?)
}

/// Drops every view and table of a database whose revision differs. Foreign keys
/// are off so dropping parent tables skips the implicit per-row delete.
fn discard_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch("PRAGMA foreign_keys=OFF;")?;
    let discarded = (|| -> Result<()> {
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let dropped = (|| -> Result<()> {
            if stored_revision(conn)? == schema::INDEX_SCHEMA_REVISION {
                return Ok(());
            }
            // Another revision may name its views as this one names tables.
            let views: Vec<String> = conn
                .prepare("SELECT name FROM sqlite_master WHERE type='view'")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for name in views {
                conn.execute_batch(&format!("DROP VIEW \"{}\";", name.replace('"', "\"\"")))?;
            }
            // Virtual tables first: dropping one removes its shadow tables.
            for virtual_only in [true, false] {
                for name in table_names(conn, virtual_only)? {
                    conn.execute_batch(&format!(
                        "DROP TABLE IF EXISTS \"{}\";",
                        name.replace('"', "\"\"")
                    ))?;
                }
            }
            conn.pragma_update(None, "user_version", 0)?;
            Ok(())
        })();
        match dropped {
            Ok(()) => conn.execute_batch("COMMIT;")?,
            Err(error) => {
                let _ = conn.execute_batch("ROLLBACK;");
                return Err(error);
            }
        }
        Ok(())
    })();
    let restored = conn.execute_batch("PRAGMA foreign_keys=ON;");
    discarded?;
    Ok(restored?)
}

/// Whether the database holds any table or view. Older builds leave only views when
/// they fail to discard a newer index.
fn holds_schema(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type IN ('table','view')
           AND name NOT LIKE 'sqlite_%')",
        [],
        |row| row.get(0),
    )?)
}

fn table_names(conn: &Connection, virtual_only: bool) -> Result<Vec<String>> {
    let mut statement = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'
           AND (?1=0 OR sql LIKE 'CREATE VIRTUAL TABLE%') ORDER BY name",
    )?;
    let names = statement
        .query_map([virtual_only], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

/// Ensures incremental auto-vacuum before tables exist; a file that held tables
/// needs one VACUUM, which is cheap once its tables are dropped.
fn enable_incremental_vacuum(conn: &Connection) -> Result<()> {
    let mode: i64 = conn.pragma_query_value(None, "auto_vacuum", |row| row.get(0))?;
    if mode == AUTO_VACUUM_INCREMENTAL {
        return Ok(());
    }
    conn.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
    let mode: i64 = conn.pragma_query_value(None, "auto_vacuum", |row| row.get(0))?;
    if mode != AUTO_VACUUM_INCREMENTAL {
        conn.execute_batch("VACUUM;")?;
    }
    Ok(())
}

/// Whether SQLite reported the database file corrupt or not a database.
pub(super) fn is_index_corrupt(error: &IndexError) -> bool {
    error.is_sqlite_corrupt()
}

/// Whether an integrity check finds the open index damaged.
pub(super) fn fails_quick_check(conn: &Connection) -> bool {
    conn.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0))
        .map_or(true, |result| result != "ok")
}

#[cfg(test)]
mod tests;
