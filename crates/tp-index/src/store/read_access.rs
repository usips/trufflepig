//! Query-only access: no DDL, no writes to `index.sqlite3`, bounded waits, and an
//! optional worktree view that reads its own bytes through a parent's index.
use super::index_checkpoint::{CHECKPOINT_DIRECTORY, is_stale_stage};
use super::{Store, StoreAccess};
use crate::index_error::{IndexContext, IndexError, Result};
use rusqlite::{Connection, Error as SqliteError, ErrorCode, OpenFlags, OptionalExtension};
use std::{path::Path, time::Duration};
use tp_kernel::coded_error::{CodedContext, CodedFailure};
use tp_kernel::path_codec::encode_path;
use tp_runtime::query_deadline::QueryDeadline;

/// Longest a reader waits on a SQLite lock (capped by its query deadline).
const READ_BUSY_TIMEOUT: Duration = Duration::from_secs(2);
/// SQLite virtual-machine steps between deadline checks.
const DEADLINE_CHECK_STEPS: i32 = 4_096;
/// A small page cache; reads of multi-gigabyte indexes go through a 256 MiB map.
const READER_PRAGMAS: &str =
    "PRAGMA query_only=ON; PRAGMA cache_size=-2048; PRAGMA mmap_size=268435456;";

impl Store {
    /// Opens a published index read-only for one query. A missing database or
    /// generation 0 is `index_warming`; the SQLite progress handler interrupts
    /// statements once `deadline` expires (see [`QueryDeadline::classify`]).
    pub fn open_read(index_root: &Path, cache: &Path, deadline: QueryDeadline) -> Result<Self> {
        let root = index_root
            .canonicalize()
            .context("canonicalize repository root")?;
        IndexError::ensure(root.is_dir(), "repository root is not a directory")?;
        let cache = match cache.canonicalize() {
            Ok(cache) => cache,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(index_warming().into());
            }
            Err(error) => {
                return Err(super::index_cache_unavailable(cache, error.into()));
            }
        };
        if !cache.is_dir() {
            return Err(super::index_cache_unavailable(
                &cache,
                std::io::Error::from(std::io::ErrorKind::NotADirectory).into(),
            ));
        }
        let database = cache.join("index.sqlite3");
        if !database.is_file() {
            super::request_republish(&cache);
            return Err(index_warming().into());
        }
        let mut conn = Connection::open_with_flags(
            &database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(deadline.cap(READ_BUSY_TIMEOUT))?;
        conn.execute_batch(READER_PRAGMAS)?;
        let handler_deadline = deadline.clone();
        conn.progress_handler(
            DEADLINE_CHECK_STEPS,
            Some(move || handler_deadline.expired()),
        )?;
        let (stored_root, generation) =
            published_state(&conn).map_err(|error| error.classify_deadline(&deadline))?;
        IndexError::ensure(
            stored_root == encode_path(&root),
            "cache belongs to another repository root",
        )?;
        if generation <= 0 {
            super::request_republish(&cache);
            return Err(index_warming().into());
        }
        super::cache_retention::record_cache_use(&cache);
        Ok(Self {
            conn,
            index_root: root.clone(),
            root,
            results_cache: cache.clone(),
            cache,
            result_sets: std::cell::OnceCell::new(),
            unreadable: std::cell::RefCell::default(),
            access: StoreAccess::Reader,
            query_deadline: Some(deadline),
        })
    }

    /// A generation-0 in-memory view for reads that need no published index.
    /// Current-path reads need no result set; explicit result sets are saved
    /// in `cache` when that optional write is available.
    pub fn unpublished(root: &Path, cache: &Path) -> Result<Self> {
        let root = root
            .canonicalize()
            .context("canonicalize repository root")?;
        IndexError::ensure(root.is_dir(), "repository root is not a directory")?;
        let cache = match cache.canonicalize() {
            Ok(cache) => cache,
            Err(_) if cache.is_absolute() => cache.to_path_buf(),
            Err(_) => std::env::current_dir()
                .context("resolve relative cache")?
                .join(cache),
        };
        let conn = Connection::open_in_memory()?;
        super::schema::create_live(&conn)?;
        super::publish::create_journal(&conn)?;
        Ok(Self {
            conn,
            index_root: root.clone(),
            root,
            results_cache: cache.clone(),
            cache,
            result_sets: std::cell::OnceCell::new(),
            unreadable: std::cell::RefCell::default(),
            access: StoreAccess::Reader,
            query_deadline: None,
        })
    }

    /// Reads current bytes from `read_root` (a linked worktree) through this
    /// index; stored paths are root-relative, so they address the same files.
    /// Result sets are saved in `results_cache`, the read root's own cache.
    pub fn reading_from(mut self, read_root: &Path, results_cache: &Path) -> Result<Self> {
        if self.access != StoreAccess::Reader {
            return Err(coded!(ReadOnlyStore, "only a query-only store reads another root").into());
        }
        let read_root = read_root.canonicalize().context("canonicalize read root")?;
        IndexError::ensure(read_root.is_dir(), "read root is not a directory")?;
        self.root = read_root;
        self.results_cache = results_cache.to_path_buf();
        super::cache_retention::record_cache_use(results_cache);
        self.result_sets = std::cell::OnceCell::new();
        Ok(self)
    }
}

/// Whether the next pass over `cache` writes a whole index: none is published,
/// or this build derives every file's rows differently. An index that cannot
/// be examined answers false, and the pass itself reports why.
pub fn needs_full_build(cache: &Path) -> bool {
    let database = cache.join("index.sqlite3");
    if !database.is_file() {
        return true;
    }
    let examined = (|| -> Result<bool> {
        let conn = Connection::open_with_flags(
            &database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(READ_BUSY_TIMEOUT)?;
        let (_, generation) = published_state(&conn)?;
        Ok(generation <= 0 || !super::published_contract::rows_current(&conn)?)
    })();
    examined.unwrap_or_else(|error| is_index_warming(&error))
}

/// Whether a process holds the writer lease of `cache`. The answer may be old by
/// the time it is used, so it only advises. A lease that cannot be examined
/// answers false, and the pass itself reports why.
pub fn is_index_writer_active(cache: &Path) -> bool {
    super::live_index::try_writer_lease(cache).is_ok_and(|lease| lease.is_none())
}

/// How long the pass now writing the index of `cache` has been staging it. Zero
/// before it has a staging directory, `None` while nobody writes.
pub fn running_build(cache: &Path) -> Option<std::time::Duration> {
    if !is_index_writer_active(cache) {
        return None;
    }
    let retained = cache.join(CHECKPOINT_DIRECTORY);
    let started = std::fs::read_dir(cache)
        .ok()?
        .flatten()
        .filter(|entry| is_stale_stage(entry, &retained).unwrap_or(false))
        .filter_map(|entry| entry.metadata().ok()?.created().ok())
        .max();
    Some(started.map_or_else(Default::default, |started| {
        started.elapsed().unwrap_or_default()
    }))
}

/// [`Store::open_read`]'s unpublished-index answer.
fn index_warming() -> tp_kernel::coded_error::CodedError {
    coded!(IndexWarming, "initial index is not published")
}

/// Whether `error` is [`Store::open_read`]'s unpublished-index answer.
pub fn is_index_warming<E: CodedFailure + ?Sized>(error: &E) -> bool {
    tp_kernel::coded_error::ErrorCode::IndexWarming.matches(error)
}

/// Whether SQLite returned its specific `CANTOPEN` result while opening an index.
/// Callers decide whether a separately verified parent is safe to use.
pub fn is_index_cannot_open(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = current {
        if cause
            .downcast_ref::<IndexError>()
            .is_some_and(IndexError::is_sqlite_cannot_open)
        {
            return true;
        }
        if cause.downcast_ref::<SqliteError>().is_some_and(|error| {
            matches!(error, SqliteError::SqliteFailure(failure, _) if failure.code == ErrorCode::CannotOpen)
        }) {
            return true;
        }
        current = cause.source();
    }
    false
}

/// The recorded root and generation; an index whose schema is still being
/// created, or stamped with another schema revision, reads as warming.
fn published_state(conn: &Connection) -> Result<(String, i64)> {
    let revision: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if revision != super::schema::INDEX_SCHEMA_REVISION {
        return Err(index_warming().into());
    }
    let has_meta: bool = conn.query_row(
        "SELECT count(*)>0 FROM sqlite_master WHERE type='table' AND name='meta'",
        [],
        |row| row.get(0),
    )?;
    if !has_meta {
        return Err(index_warming().into());
    }
    let read = |key: &str| -> Result<Option<String>> {
        Ok(conn
            .query_row("SELECT value FROM meta WHERE key=?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    };
    let root = read("root")?.with_coded_context(index_warming)?;
    let generation = read("generation")?
        .with_coded_context(index_warming)?
        .parse()?;
    Ok((root, generation))
}
