//! A per-root WAL index published atomically from an on-disk staging database.

mod cache_access;
mod cache_retention;
mod contents;
pub(crate) mod current_source;
mod definition_id;
pub(crate) mod facts;
mod facts_reader;
mod file_facts;
mod index_checkpoint;
mod index_deadline;
mod index_pass;
#[cfg(feature = "semantic")]
pub(crate) mod index_readiness;
mod inheritance;
mod interning;
mod live_facts;
mod live_index;
mod module_config;
mod module_resolver;
mod occurrence_lookup;
mod php_resolver;
mod publish;
mod published_contract;
mod read_access;
#[cfg(feature = "semantic")]
pub(crate) mod region_bodies;
#[cfg(feature = "semantic")]
pub(crate) mod region_keys;
mod regions;
mod republish_request;
mod scan;
mod schema;
pub mod seed;
mod staged_build;
#[cfg(test)]
mod tests;
mod worktree_seed_source;

use crate::index_error::{IndexContext, IndexError, Result};
use crate::results::ResultSetStore;
pub use cache_access::{
    index_cache_unavailable, is_index_cache_unavailable, preflight_results_cache,
};
pub use cache_retention::{has_obsolete_index, last_cache_use, remove_obsolete_index};
pub(crate) use contents::ContentReader;
#[cfg(all(test, feature = "semantic"))]
pub(crate) use contents::insert_content;
pub use contents::read_content;
pub(crate) use contents::undamaged;
#[cfg(test)]
pub(crate) use facts::MAX_CANDIDATES;
pub(crate) use file_facts::call_edges;
pub use file_facts::{FileOccurrence, file_occurrences};
pub use index_checkpoint::{
    IndexProgress, IndexProgressPhase, read_index_progress, sweep_stale_stages,
};
pub(crate) use occurrence_lookup::{
    GLOBAL_CANDIDATES, NamedFile, OccurrenceLookup, OccurrenceSite,
};
pub use read_access::{
    is_index_cannot_open, is_index_warming, is_index_writer_active, needs_full_build, running_build,
};
pub use republish_request::{request_republish, take_republish_request};
use rusqlite::{Connection, OptionalExtension};
pub(crate) use scan::{MAX_SOURCE_BYTES, extraction_cache_version};
pub use seed::{ensure_seeded, ensure_seeded_until, ensure_seeded_within, read_seed_outcome};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tp_kernel::coded_error::CodedContext;
use tp_kernel::identity::ContentRevision;
use tp_runtime::query_deadline::QueryDeadline;
pub use worktree_seed_source::linked_worktree_main_checkout;

pub use index_deadline::{INLINE_MAINTENANCE_MAX, inline_maintenance_deadline};
pub(crate) use live_index::keep_wal_on_close;

const INDEX_LEASE_POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Coverage {
    pub total_files: usize,
    pub indexed_files: usize,
    pub excluded_files: usize,
    pub parse_failures: usize,
    pub semantic_files: usize,
    pub walk_failures: usize,
    pub truncated_files: usize,
    pub indexed_bytes: u64,
}

/// One published scan of the configured root; files were observed over an interval.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Publication {
    pub index_epoch: String,
    pub generation: i64,
    pub root: String,
    pub capture_started_ms: u64,
    pub capture_completed_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PublishedFile {
    pub path: String,
    pub revision: Option<ContentRevision>,
    pub status: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PublishedFiles {
    pub publication: Publication,
    pub files: Vec<PublishedFile>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PublicationChange {
    pub generation: i64,
    pub path: String,
    pub before_revision: Option<ContentRevision>,
    pub after_revision: Option<ContentRevision>,
    pub before_status: Option<String>,
    pub after_status: Option<String>,
    pub kind: String,
}

/// Completeness describes published observations; edits between scans remain unseen.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PublicationObservations {
    pub from_generation: i64,
    pub to_generation: i64,
    pub retained_generation_floor: i64,
    pub complete: bool,
    pub changes: Vec<PublicationChange>,
}

/// A per-root index connection. [`Store::open`] is the writer (index, init,
/// sessions, reconciler); [`Store::open_read`] is the query-only reader, which
/// may read bytes from another checkout via [`Store::reading_from`].
pub struct Store {
    pub conn: Connection,
    /// Root whose current bytes reads verify and render.
    pub root: PathBuf,
    /// Root the published index describes; equals `root` unless reading from a worktree.
    index_root: PathBuf,
    cache: PathBuf,
    /// Cache holding this store's `results.sqlite3`.
    results_cache: PathBuf,
    query_deadline: Option<QueryDeadline>,
    result_sets: std::cell::OnceCell<ResultSetStore>,
    /// Files whose stored bytes a query could not read, until it reports them.
    unreadable: std::cell::RefCell<Vec<UnreadableFile>>,
    access: StoreAccess,
}

/// A published file whose stored bytes are damaged and not on disk either.
pub(crate) struct UnreadableFile {
    pub(crate) path: Box<str>,
    pub(crate) revision: Box<str>,
    /// Its facts are lost too, so the query produced no hit for it.
    pub(crate) skipped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StoreAccess {
    Writer,
    Reader,
}

impl Store {
    pub fn open(root: &Path, cache: &Path) -> Result<Self> {
        Self::open_inner(root, cache, None)
    }

    /// Opens a writer for query-scoped reconciliation with the supplied deadline.
    pub fn open_for_reconcile(root: &Path, cache: &Path, deadline: QueryDeadline) -> Result<Self> {
        Self::open_inner(root, cache, Some(deadline))
    }

    fn open_inner(root: &Path, cache: &Path, deadline: Option<QueryDeadline>) -> Result<Self> {
        if let Some(deadline) = &deadline {
            index_deadline::check(deadline)?;
        }
        let root = root
            .canonicalize()
            .context("canonicalize repository root")?;
        IndexError::ensure(root.is_dir(), "repository root is not a directory")?;
        std::fs::create_dir_all(cache)
            .map_err(|error| cache_access::index_cache_unavailable(cache, error.into()))?;
        let cache = cache
            .canonicalize()
            .map_err(|error| cache_access::index_cache_unavailable(cache, error.into()))?;
        IndexError::ensure(
            !root.starts_with(&cache),
            "cache must not contain the repository root",
        )?;
        if let Some(deadline) = &deadline {
            index_deadline::check(deadline)?;
        }
        let conn = live_index::open(&cache, &root, deadline.as_ref())?;
        cache_retention::record_cache_use(&cache);
        Ok(Self {
            conn,
            index_root: root.clone(),
            root,
            results_cache: cache.clone(),
            cache,
            query_deadline: deadline,
            result_sets: std::cell::OnceCell::new(),
            unreadable: std::cell::RefCell::default(),
            access: StoreAccess::Writer,
        })
    }

    pub(crate) fn note_unreadable(&self, path: &str, revision: &str, skipped: bool) {
        let mut unreadable = self.unreadable.borrow_mut();
        let known = |file: &&mut UnreadableFile| &*file.path == path && &*file.revision == revision;
        match unreadable.iter_mut().find(known) {
            Some(file) => file.skipped |= skipped,
            None => unreadable.push(UnreadableFile {
                path: path.into(),
                revision: revision.into(),
                skipped,
            }),
        }
    }

    pub(crate) fn take_unreadable(&self) -> Vec<UnreadableFile> {
        self.unreadable.take()
    }

    /// The root this index describes; differs from `root` for a worktree view.
    pub fn index_root(&self) -> &Path {
        &self.index_root
    }

    /// The cache holding `index.sqlite3`.
    pub fn index_cache(&self) -> &Path {
        &self.cache
    }

    /// The cache holding `results.sqlite3`; the read root's own cache in a
    /// worktree view, otherwise [`Store::index_cache`].
    pub fn results_cache(&self) -> &Path {
        &self.results_cache
    }

    /// Makes result-cache reads and writes part of the same bounded query.
    pub fn with_query_deadline(mut self, deadline: QueryDeadline) -> Self {
        self.query_deadline = Some(deadline);
        self.result_sets = std::cell::OnceCell::new();
        self
    }

    /// Returns the caller's unchanged deadline when this store serves a query.
    pub fn query_deadline(&self) -> Option<&QueryDeadline> {
        self.query_deadline.as_ref()
    }

    /// Result sets live in `<results cache>/results.sqlite3`, never in the index,
    /// so saving them never waits behind a publication.
    pub fn result_sets(&self) -> Result<&ResultSetStore> {
        if let Some(opened) = self.result_sets.get() {
            return Ok(opened);
        }
        cache_access::preflight_results_cache(&self.results_cache, self.query_deadline.as_ref())?;
        let opened = match &self.query_deadline {
            Some(deadline) => ResultSetStore::open_with_deadline(&self.results_cache, deadline),
            None => ResultSetStore::open(&self.results_cache),
        }
        .map_err(|error| cache_access::index_cache_unavailable(&self.results_cache, error))?;
        Ok(self.result_sets.get_or_init(|| opened))
    }

    pub fn generation(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key='generation'", [], |row| {
                row.get::<_, String>(0)
            })?
            .parse()?)
    }

    pub fn coverage(&self) -> Result<Coverage> {
        let value: String =
            self.conn
                .query_row("SELECT value FROM meta WHERE key='coverage'", [], |row| {
                    row.get(0)
                })?;
        Ok(serde_json::from_str(&value)?)
    }

    /// Returns no interval for an index that has never published a captured scan.
    pub fn publication(&self) -> Result<Option<Publication>> {
        let value: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key='publication'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }

    /// Reads metadata and file revisions/content from the same SQLite snapshot.
    /// Publication is local to this database, not atomic with any history database.
    pub fn with_publication<T, E>(
        &self,
        read: impl FnOnce(&Connection, &Publication) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E>
    where
        E: From<IndexError>,
    {
        let transaction = self
            .conn
            .unchecked_transaction()
            .map_err(IndexError::from)?;
        let publication = self
            .publication()?
            .with_coded_context(|| coded!(WorkingTreeUnavailable, "no published capture"))
            .map_err(IndexError::from)?;
        let result = read(&transaction, &publication)?;
        transaction.commit().map_err(IndexError::from)?;
        Ok(result)
    }

    pub fn published_files(&self) -> Result<PublishedFiles> {
        self.with_publication(|conn, publication| {
            let count: i64 = conn.query_row("SELECT count(*) FROM files", [], |row| row.get(0))?;
            let mut files = Vec::with_capacity(count.try_into()?);
            let mut statement =
                conn.prepare("SELECT path,revision,status,bytes FROM files ORDER BY path")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let revision: Option<String> = row.get(1)?;
                files.push(PublishedFile {
                    path: row.get(0)?,
                    revision: revision
                        .as_deref()
                        .map(ContentRevision::parse)
                        .transpose()?,
                    status: row.get(2)?,
                    bytes: row.get::<_, i64>(3)?.try_into()?,
                });
            }
            Ok(PublishedFiles {
                publication: publication.clone(),
                files,
            })
        })
    }

    pub fn observations_since(&self, generation: i64) -> Result<PublicationObservations> {
        self.with_publication(|conn, publication| {
            publish::observations_since(conn, generation, publication.generation)
        })
    }

    pub fn index(&mut self) -> Result<Coverage> {
        if self.access != StoreAccess::Writer {
            return Err(coded!(ReadOnlyStore, "indexing requires Store::open").into());
        }
        self.index_with_resolver(resolve_all)
    }

    /// Reconciles within one request deadline, polling briefly for the writer lease.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "public Store deadline methods take QueryDeadline consistently by value"
    )]
    pub fn index_until(&mut self, deadline: QueryDeadline) -> Result<Option<Coverage>> {
        self.index_with_deadline(&deadline, true)
    }

    /// Makes one bounded indexing attempt without waiting for another writer.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "public Store deadline methods take QueryDeadline consistently by value"
    )]
    pub fn index_available_until(&mut self, deadline: QueryDeadline) -> Result<Option<Coverage>> {
        self.index_with_deadline(&deadline, false)
    }

    fn index_with_deadline(
        &mut self,
        deadline: &QueryDeadline,
        wait_for_writer: bool,
    ) -> Result<Option<Coverage>> {
        if self.access != StoreAccess::Writer {
            return Err(
                coded!(ReadOnlyStore, "indexing requires Store::open_for_reconcile").into(),
            );
        }
        index_deadline::check(deadline)?;
        let writer_lock = self
            .writer_lease_file()
            .map_err(|error| index_deadline::classify(deadline, error))?;
        loop {
            index_deadline::check(deadline)?;
            match writer_lock.try_lock().map_err(std::io::Error::from) {
                Ok(()) => {
                    if let Err(error) = index_deadline::install(&mut self.conn, deadline) {
                        let _ = index_deadline::clear(&mut self.conn);
                        return Err(index_deadline::classify(
                            deadline,
                            cache_access::index_cache_unavailable(&self.cache, error),
                        ));
                    }
                    let result = self
                        .index_leased(writer_lock, resolve_all, Some(deadline))
                        .map_err(|error| {
                            index_deadline::classify(
                                deadline,
                                cache_access::index_cache_unavailable(&self.cache, error),
                            )
                        });
                    let clear = index_deadline::clear(&mut self.conn);
                    return match (result, clear) {
                        (Err(error), _) => Err(error),
                        (Ok(_), Err(error)) => Err(index_deadline::classify(
                            deadline,
                            cache_access::index_cache_unavailable(&self.cache, error),
                        )),
                        (Ok(coverage), Ok(())) => Ok(coverage),
                    };
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if !wait_for_writer {
                        return Ok(None);
                    }
                    std::thread::sleep(deadline.cap(INDEX_LEASE_POLL_INTERVAL));
                }
                Err(error) => {
                    return Err(index_deadline::classify(
                        deadline,
                        cache_access::index_cache_unavailable(&self.cache, error.into()),
                    ));
                }
            }
        }
    }

    fn writer_lease_file(&self) -> Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.cache.join(index_checkpoint::WRITER_LEASE_FILE))
            .map_err(|error| cache_access::index_cache_unavailable(&self.cache, error.into()))
    }

    fn index_with_resolver(
        &mut self,
        resolve_staged: impl FnOnce(&mut Connection) -> Result<()>,
    ) -> Result<Coverage> {
        let writer_lock = self.writer_lease_file()?;
        writer_lock
            .lock()
            .map_err(|error| cache_access::index_cache_unavailable(&self.cache, error.into()))?;
        self.index_leased(writer_lock, resolve_staged, None)?
            .context("explicit indexing did not produce a publication")
    }
}

/// The full resolver pass over a staged index. Global name candidates need none:
/// readers derive them from the definitions ([`occurrence_lookup`]).
fn resolve_all(staged: &mut Connection) -> Result<()> {
    php_resolver::resolve(staged)?;
    module_resolver::resolve(staged)
}
