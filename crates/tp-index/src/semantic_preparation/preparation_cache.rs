use super::{PreparationState, PreparationStatus, PublishedGeneration};
use crate::index_error::{IndexContext, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tp_semantic::Embedding;
#[cfg(feature = "semantic")]
use tp_semantic::{
    ContentKey,
    embedding_store::{EmbeddingSnapshot, EmbeddingStore, StoreLocation},
};

const RUN_RETENTION: i64 = 256;
const PREPARATION_DATABASE: &str = "preparation.sqlite3";
/// Held by the process whose preparation may write for a root.
pub(crate) const LEASE_FILE: &str = "preparation.lock";

#[cfg(test)]
thread_local! {
    static BETWEEN_FILE_AND_TABLES: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs `action` once inside the next [`PreparationCache::open`] of this thread, at
/// the point where the file exists without its tables.
#[cfg(test)]
pub(super) fn run_between_file_and_tables(action: impl FnOnce() + 'static) {
    BETWEEN_FILE_AND_TABLES.set(Some(Box::new(action)));
}

#[cfg(test)]
fn between_file_and_tables() {
    if let Some(action) = BETWEEN_FILE_AND_TABLES.take() {
        action();
    }
}

#[derive(Clone, Debug)]
pub(super) struct RunRecord {
    pub state: PreparationState,
    pub cursor: usize,
    pub total: usize,
    pub cached: usize,
    pub missing: usize,
    pub failures: usize,
    pub error: Option<String>,
}

pub(super) struct PreparationCache {
    pub(super) db: Connection,
    #[cfg(feature = "semantic")]
    location: StoreLocation,
    /// Opened by the first vector written; readers never need it.
    #[cfg(feature = "semantic")]
    store: Option<EmbeddingStore>,
}

pub(super) enum CachedSnapshot {
    #[cfg(feature = "semantic")]
    Semantic(EmbeddingSnapshot),
    #[cfg(not(feature = "semantic"))]
    Completions,
}

impl PreparationCache {
    pub(super) fn open(root: &Path, directory: &Path) -> Result<Self> {
        #[cfg(not(feature = "semantic"))]
        let _ = root;
        fs::create_dir_all(directory).context("create preparation cache directory")?;
        let db = Connection::open(directory.join(PREPARATION_DATABASE))?;
        db.busy_timeout(std::time::Duration::from_secs(10))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        #[cfg(test)]
        between_file_and_tables();
        // One transaction: a reader that finds the file sees every table or none.
        db.execute_batch(
            "BEGIN IMMEDIATE;
             CREATE TABLE IF NOT EXISTS preparation_epoch(
                 id INTEGER PRIMARY KEY CHECK(id=1),
                 index_epoch TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS preparation_requests(
                 id INTEGER PRIMARY KEY CHECK(id=1),
                 requested_generation INTEGER NOT NULL);
             INSERT OR IGNORE INTO preparation_requests VALUES(1,0);
             CREATE TABLE IF NOT EXISTS preparation_runs(
                 generation INTEGER PRIMARY KEY,
                 state TEXT NOT NULL,
                 cursor INTEGER NOT NULL,
                 total INTEGER NOT NULL,
                 cached INTEGER NOT NULL,
                 missing INTEGER NOT NULL,
                 failures INTEGER NOT NULL,
                 error TEXT,
                 updated_ms INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS preparation_completions(
                 content_key TEXT PRIMARY KEY,
                 outcome TEXT NOT NULL CHECK(outcome IN ('complete','failed')),
                 error TEXT,
                 completed_ms INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS preparation_runs_updated
                 ON preparation_runs(updated_ms,generation);
             COMMIT;",
        )?;
        #[cfg(feature = "semantic")]
        let location = StoreLocation::resolve(root, directory)?;
        Ok(Self {
            db,
            #[cfg(feature = "semantic")]
            location,
            #[cfg(feature = "semantic")]
            store: None,
        })
    }

    /// Whether a root has ever requested preparation; opening would create its state.
    pub(super) fn exists(directory: &Path) -> bool {
        directory.join(PREPARATION_DATABASE).is_file()
    }

    /// Binds run state to a published index epoch. A recreated index restarts its
    /// generations, so runs are discarded and the request is clamped, keeping the
    /// opt-in; completions and vectors are keyed by content and survive.
    pub(super) fn bind_epoch(&mut self, published: &PublishedGeneration) -> Result<()> {
        let epoch = self.run_epoch(published)?;
        if published.generation <= 0 || is_bound(&self.db, &epoch)? {
            return Ok(());
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if is_bound(&tx, &epoch)? {
            return Ok(());
        }
        tx.execute("DELETE FROM preparation_runs", [])?;
        tx.execute(
            "UPDATE preparation_requests
             SET requested_generation=min(requested_generation,?1) WHERE id=1",
            [published.generation],
        )?;
        tx.execute(
            "INSERT INTO preparation_epoch(id,index_epoch) VALUES(1,?1)
             ON CONFLICT(id) DO UPDATE SET index_epoch=excluded.index_epoch",
            [&epoch],
        )?;
        Ok(tx.commit()?)
    }

    #[cfg(feature = "semantic")]
    fn run_epoch(&self, published: &PublishedGeneration) -> Result<String> {
        run_epoch(&self.location, published)
    }

    #[cfg(not(feature = "semantic"))]
    #[expect(clippy::unnecessary_wraps, reason = "same signature as with vectors")]
    fn run_epoch(&self, published: &PublishedGeneration) -> Result<String> {
        Ok(published.index_epoch.clone())
    }

    pub(super) fn requested_generation(&self) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT requested_generation FROM preparation_requests WHERE id=1",
            [],
            |row| row.get(0),
        )?)
    }

    /// Records a request made before any generation exists. The first publication
    /// answers it, because a sweep always takes the published generation.
    pub(super) fn request_first_generation(&mut self) -> Result<bool> {
        self.request(1)
    }

    pub(super) fn request(&mut self, generation: i64) -> Result<bool> {
        let previous = self.requested_generation()?;
        self.db.execute(
            "UPDATE preparation_requests SET requested_generation=max(requested_generation,?1) WHERE id=1",
            [generation],
        )?;
        Ok(previous >= generation)
    }

    pub(super) fn run(&self, generation: i64) -> Result<Option<RunRecord>> {
        self.db
            .query_row(
                "SELECT generation,state,cursor,total,cached,missing,failures,error
                 FROM preparation_runs WHERE generation=?1",
                [generation],
                |row| {
                    Ok(RunRecord {
                        state: row.get::<_, String>(1)?.parse().map_err(|error: String| {
                            rusqlite::Error::FromSqlConversionFailure(
                                1,
                                rusqlite::types::Type::Text,
                                Box::new(std::io::Error::new(ErrorKind::InvalidData, error)),
                            )
                        })?,
                        cursor: row.get::<_, i64>(2)?.try_into().map_err(|_| {
                            rusqlite::Error::FromSqlConversionFailure(
                                2,
                                rusqlite::types::Type::Integer,
                                Box::new(std::io::Error::new(
                                    ErrorKind::InvalidData,
                                    "negative preparation cursor",
                                )),
                            )
                        })?,
                        total: row.get::<_, i64>(3)?.try_into().map_err(|_| {
                            rusqlite::Error::FromSqlConversionFailure(
                                3,
                                rusqlite::types::Type::Integer,
                                Box::new(std::io::Error::new(
                                    ErrorKind::InvalidData,
                                    "invalid preparation total",
                                )),
                            )
                        })?,
                        cached: row.get::<_, i64>(4)?.try_into().map_err(|_| {
                            rusqlite::Error::FromSqlConversionFailure(
                                4,
                                rusqlite::types::Type::Integer,
                                Box::new(std::io::Error::new(
                                    ErrorKind::InvalidData,
                                    "invalid cached count",
                                )),
                            )
                        })?,
                        missing: row.get::<_, i64>(5)?.try_into().map_err(|_| {
                            rusqlite::Error::FromSqlConversionFailure(
                                5,
                                rusqlite::types::Type::Integer,
                                Box::new(std::io::Error::new(
                                    ErrorKind::InvalidData,
                                    "invalid missing count",
                                )),
                            )
                        })?,
                        failures: row.get::<_, i64>(6)?.try_into().map_err(|_| {
                            rusqlite::Error::FromSqlConversionFailure(
                                6,
                                rusqlite::types::Type::Integer,
                                Box::new(std::io::Error::new(
                                    ErrorKind::InvalidData,
                                    "invalid failure count",
                                )),
                            )
                        })?,
                        error: row.get(7)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub(super) fn begin(
        &mut self,
        generation: i64,
        total: usize,
        reset_terminal: bool,
    ) -> Result<RunRecord> {
        let existing = self.run(generation)?;
        if let Some(existing) = existing {
            if reset_terminal && existing.state.terminal() {
                self.reset_terminal_run(generation, Some(total))?;
                return self
                    .run(generation)
                    .and_then(|record| record.context("preparation run was not persisted"));
            }
            return Ok(existing);
        }
        let now = timestamp_ms();
        self.db.execute(
            "INSERT INTO preparation_runs
             (generation,state,cursor,total,cached,missing,failures,error,updated_ms)
             VALUES(?1,'running',0,?2,0,0,0,NULL,?3)
             ON CONFLICT(generation) DO UPDATE SET
               state='running',cursor=0,total=excluded.total,cached=0,
               missing=0,failures=0,error=NULL,updated_ms=excluded.updated_ms",
            params![generation, total as i64, now],
        )?;
        self.prune_runs(generation)?;
        self.run(generation)
            .and_then(|record| record.context("preparation run was not persisted"))
    }

    /// Reopens a terminal run for an explicit preparation request.
    pub(super) fn reset_terminal(&mut self, generation: i64) -> Result<bool> {
        self.reset_terminal_run(generation, None)
    }

    fn reset_terminal_run(&mut self, generation: i64, total: Option<usize>) -> Result<bool> {
        let tx = self.db.transaction()?;
        let changed = tx.execute(
            "UPDATE preparation_runs SET state='running',cursor=0,cached=0,
             total=coalesce(?2,total),missing=0,failures=0,error=NULL,updated_ms=?3
             WHERE generation=?1 AND state IN ('completed','superseded','failed','capacity')",
            params![generation, total.map(|total| total as i64), timestamp_ms()],
        )?;
        if changed != 0 {
            tx.execute(
                "DELETE FROM preparation_completions WHERE outcome='failed'",
                [],
            )?;
        }
        tx.commit()?;
        Ok(changed != 0)
    }

    pub(super) fn progress(
        &mut self,
        generation: i64,
        cursor: usize,
        total: usize,
        cached: usize,
        missing: usize,
        failures: usize,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE preparation_runs SET state='running',cursor=?2,total=?3,cached=?4,
             missing=?5,failures=?6,error=NULL,updated_ms=?7 WHERE generation=?1",
            params![
                generation,
                cursor as i64,
                total as i64,
                cached as i64,
                missing as i64,
                failures as i64,
                timestamp_ms(),
            ],
        )?;
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal SQLite update writes all preparation_runs columns in one row"
    )]
    pub(super) fn finish(
        &mut self,
        generation: i64,
        state: PreparationState,
        cursor: usize,
        total: usize,
        cached: usize,
        missing: usize,
        failures: usize,
        error: Option<&str>,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE preparation_runs SET state=?2,cursor=?3,total=?4,cached=?5,
             missing=?6,failures=?7,error=?8,updated_ms=?9 WHERE generation=?1",
            params![
                generation,
                state.as_str(),
                cursor as i64,
                total as i64,
                cached as i64,
                missing as i64,
                failures as i64,
                error,
                timestamp_ms(),
            ],
        )?;
        Ok(())
    }

    pub(super) fn supersede_older(&mut self, generation: i64) -> Result<()> {
        self.db.execute(
            "UPDATE preparation_runs SET state='superseded',
             error=coalesce(error,'source generation superseded'),updated_ms=?1
             WHERE generation<?2 AND state='running'",
            params![timestamp_ms(), generation],
        )?;
        Ok(())
    }

    pub(super) fn supersede_generation(
        &mut self,
        generation: i64,
        total: usize,
        error: &str,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO preparation_runs
             (generation,state,cursor,total,cached,missing,failures,error,updated_ms)
             VALUES(?1,'superseded',0,?2,0,0,0,?3,?4)
             ON CONFLICT(generation) DO UPDATE SET
               state=CASE WHEN preparation_runs.state='running' THEN 'superseded'
                          ELSE preparation_runs.state END,
               error=CASE WHEN preparation_runs.state='running'
                          THEN excluded.error ELSE preparation_runs.error END,
               updated_ms=excluded.updated_ms",
            params![generation, total as i64, error, timestamp_ms()],
        )?;
        Ok(())
    }

    pub(super) fn complete_many(
        &mut self,
        entries: impl IntoIterator<Item = (String, Embedding)>,
    ) -> Result<()> {
        let entries = entries.into_iter().collect::<Vec<_>>();
        if entries.is_empty() {
            return Ok(());
        }
        #[cfg(feature = "semantic")]
        {
            let store = match &mut self.store {
                Some(store) => store,
                None => self.store.insert(EmbeddingStore::open(&self.location)?),
            };
            store.put_many(entries.iter().map(|(key, vector)| (key.as_str(), vector)))?;
        }
        let tx = self.db.transaction()?;
        for (key, _) in entries {
            tx.execute(
                "INSERT OR IGNORE INTO preparation_completions
                 (content_key,outcome,error,completed_ms) VALUES(?1,'complete',NULL,?2)",
                params![key, timestamp_ms()],
            )?;
        }
        Ok(tx.commit()?)
    }

    pub(super) fn fail(&mut self, key: &str, error: &str) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO preparation_completions
             (content_key,outcome,error,completed_ms) VALUES(?1,'failed',?2,?3)",
            params![key, error, timestamp_ms()],
        )?;
        Ok(())
    }

    /// Removes completion metadata for content absent from the current source.
    pub(super) fn prune_completions<I, S>(&mut self, current_keys: I) -> Result<()>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let tx = self.db.transaction()?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS preparation_current_content(
                 content_key TEXT PRIMARY KEY);
             DELETE FROM preparation_current_content;",
        )?;
        for key in current_keys {
            tx.execute(
                "INSERT OR IGNORE INTO preparation_current_content(content_key) VALUES(?1)",
                [key.as_ref()],
            )?;
        }
        tx.execute(
            "DELETE FROM preparation_completions
             WHERE content_key NOT IN
               (SELECT content_key FROM preparation_current_content)",
            [],
        )?;
        Ok(tx.commit()?)
    }

    pub(super) fn completion(&self, key: &str) -> Result<Option<bool>> {
        self.db
            .query_row(
                "SELECT outcome='complete' FROM preparation_completions WHERE content_key=?1",
                [key],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub(super) fn snapshot(&self) -> Result<CachedSnapshot> {
        #[cfg(feature = "semantic")]
        {
            Ok(CachedSnapshot::Semantic(EmbeddingSnapshot::open(
                &self.location,
            )?))
        }
        #[cfg(not(feature = "semantic"))]
        {
            Ok(CachedSnapshot::Completions)
        }
    }

    /// A successful preparation is cached only while its verified vector exists.
    pub(super) fn is_cached_in(&self, key: &str, snapshot: &CachedSnapshot) -> Result<bool> {
        #[cfg(feature = "semantic")]
        {
            let CachedSnapshot::Semantic(snapshot) = snapshot;
            Ok(snapshot.get(&ContentKey::parse(key)?)?.is_some())
        }
        #[cfg(not(feature = "semantic"))]
        {
            let _ = snapshot;
            Ok(self.completion(key)?.is_some_and(|success| success))
        }
    }

    pub(super) fn counts_for_status(
        &self,
        generation: i64,
        total: usize,
        cached: usize,
        missing: usize,
        failures: usize,
    ) -> Result<PreparationStatus> {
        let run = self.run(generation)?;
        let (state, cursor, run_failures, error) = run
            .as_ref()
            .map(|run| (run.state, run.cursor, run.failures, run.error.clone()))
            .unwrap_or((PreparationState::Idle, 0, 0, None));
        let (state, error) = if state == PreparationState::Completed && missing > 0 {
            (
                PreparationState::Capacity,
                error.or_else(|| Some("embedding cache capacity cannot retain all content".into())),
            )
        } else {
            (state, error)
        };
        Ok(PreparationStatus {
            generation,
            state,
            cursor,
            total,
            cached,
            missing,
            failures: failures.max(run_failures),
            error,
        })
    }

    /// Keeps the newest generations and always the run just begun.
    fn prune_runs(&mut self, newest: i64) -> Result<()> {
        self.db.execute(
            "DELETE FROM preparation_runs
             WHERE generation<>?2 AND generation NOT IN
               (SELECT generation FROM preparation_runs ORDER BY generation DESC LIMIT ?1)",
            params![RUN_RETENTION, newest],
        )?;
        Ok(())
    }

    /// Persists a worker failure even when the sweep failed before `begin`.
    pub(super) fn record_worker_error(&mut self, generation: i64, message: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO preparation_runs
             (generation,state,cursor,total,cached,missing,failures,error,updated_ms)
             VALUES(?1,'failed',0,0,0,0,1,?2,?3)
             ON CONFLICT(generation) DO UPDATE SET
               state='failed',failures=max(preparation_runs.failures,1),
               error=?2,updated_ms=?3",
            params![generation, message, timestamp_ms()],
        )?;
        Ok(())
    }
}

/// A search opts this root in once, across index epochs, just as a nonzero
/// requested generation does. A different checkout cannot inherit its marker.
fn search_marker(root: &Path, cache: &Path) -> PathBuf {
    let identity = blake3::hash(root.as_os_str().as_encoded_bytes());
    cache.join(format!("prepare-requested-{identity}"))
}

/// Opts a canonical root into background preparation without taking SQLite
/// locks. Its daemon picks this up on a maintenance tick or after publication.
pub fn request_from_search(root: &Path, cache: &Path) -> Result<()> {
    let marker = search_marker(root, cache);
    if marker.is_file() {
        return Ok(());
    }
    match File::create_new(&marker) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists && marker.is_file() => Ok(()),
        Err(error) => Err(error).context("request background preparation"),
    }
}

pub(super) fn search_requested(root: &Path, cache: &Path) -> Result<bool> {
    match fs::metadata(search_marker(root, cache)) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("check background preparation request"),
    }
}

/// Whether a persisted request still needs a sweep of `published`. Reads without
/// creating state; a run bound to another epoch is stale and the sweep rebinds it.
pub(super) fn has_pending_sweep(
    root: &Path,
    directory: &Path,
    published: &PublishedGeneration,
) -> Result<bool> {
    if published.generation <= 0 || !PreparationCache::exists(directory) {
        return Ok(false);
    }
    let db = Connection::open(directory.join(PREPARATION_DATABASE))?;
    db.busy_timeout(std::time::Duration::from_secs(1))?;
    // Another process may have created the file and not its tables yet.
    let created: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master
                       WHERE type='table' AND name='preparation_requests')",
        [],
        |row| row.get(0),
    )?;
    if !created {
        return search_requested(root, directory);
    }
    let requested: Option<i64> = db
        .query_row(
            "SELECT requested_generation FROM preparation_requests WHERE id=1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if requested.is_none_or(|requested| requested <= 0) {
        return search_requested(root, directory);
    }
    #[cfg(feature = "semantic")]
    let epoch = run_epoch(&StoreLocation::resolve(root, directory)?, published)?;
    #[cfg(not(feature = "semantic"))]
    let (epoch, _) = (&published.index_epoch, root);
    if bound_epoch(&db)?.as_deref() != Some(epoch.as_str()) {
        return Ok(true);
    }
    let state: Option<String> = db
        .query_row(
            "SELECT state FROM preparation_runs WHERE generation=?1",
            [published.generation],
            |row| row.get(0),
        )
        .optional()?;
    Ok(!state
        .as_deref()
        .is_some_and(|state| matches!(state, "completed" | "failed" | "capacity")))
}

/// Store part of a run epoch read before the store exists.
const NO_STORE: &str = "no-store";

/// Whether run state already belongs to `epoch`. One read before the store existed must
/// not undo the binding of a sweep that has created the store since.
fn is_bound(db: &Connection, epoch: &str) -> Result<bool> {
    let Some(bound) = bound_epoch(db)? else {
        return Ok(false);
    };
    let same_index = |index: &str| bound.split(';').next() == Some(index);
    Ok(bound == epoch
        || epoch
            .strip_suffix(NO_STORE)
            .and_then(|epoch| epoch.strip_suffix(';'))
            .is_some_and(same_index))
}

/// Runs count as done only for one index and one vector store: a store that replaced a
/// damaged one may lack vectors a finished run had stored.
#[cfg(feature = "semantic")]
fn run_epoch(location: &StoreLocation, published: &PublishedGeneration) -> Result<String> {
    let store = EmbeddingSnapshot::open(location)
        .and_then(|snapshot| snapshot.store_id())
        .or_else(|error| {
            // The repair that follows gives the store a new identity.
            if error.is_sqlite_damaged() {
                Ok(None)
            } else {
                Err(error)
            }
        })?;
    Ok(format!(
        "{};{}",
        published.index_epoch,
        store.as_deref().unwrap_or(NO_STORE)
    ))
}

/// The epoch run state belongs to; `None` before the first bind.
fn bound_epoch(db: &Connection) -> Result<Option<String>> {
    let table: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='preparation_epoch')",
        [],
        |row| row.get(0),
    )?;
    if !table {
        return Ok(None);
    }
    Ok(db
        .query_row(
            "SELECT index_epoch FROM preparation_epoch WHERE id=1",
            [],
            |row| row.get(0),
        )
        .optional()?)
}

/// Cross-process lease for the one background sweep allowed for a root.
pub(super) struct PreparationLease {
    file: File,
    _path: PathBuf,
}

impl PreparationLease {
    pub(super) fn try_acquire(directory: &Path) -> Result<Option<Self>> {
        fs::create_dir_all(directory)?;
        let directory = fs::canonicalize(directory)?;
        let path = directory.join(LEASE_FILE);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)?;
        match file.try_lock().map_err(std::io::Error::from) {
            Ok(()) => Ok(Some(Self { file, _path: path })),
            Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error).context("acquire preparation lease"),
        }
    }
}

impl Drop for PreparationLease {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

pub(super) fn timestamp_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}
