//! `<cache>/results.sqlite3`: persisted result sets, apart from the published
//! index so saving a query's results never waits behind a publication.
use super::{
    MAX_HITS, MAX_SETS, PackedEntries, ResultEntry, StoredResultSet, decode, encode_bounded,
    matched_hits, now, record_omitted_hits,
};
use crate::index_error::{IndexContext, IndexError, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{path::Path, thread, time::Duration};
use tp_kernel::coded_error::{CodedContext, CodedFailure};
use tp_kernel::identity::{ResultHandle, ResultSetId};
use tp_runtime::query_deadline::QueryDeadline;

mod result_set_schema;

const TTL_SECONDS: i64 = 600;
const MAINTENANCE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const SQL_BUSY_SLICE: Duration = Duration::from_millis(25);
const BUSY_RETRY_PAUSE: Duration = Duration::from_millis(3);
const SQL_CHECK_STEPS: i32 = 1_024;
/// Free pages one save returns to the filesystem; inserts reuse the rest.
const VACUUM_PAGES_PER_SAVE: u32 = 1_024;
pub const RESULTS_DATABASE: &str = "results.sqlite3";

/// A stored set as [`ResultSetStore`] persists it, with its entries still packed.
#[derive(Debug, Deserialize, Serialize)]
pub struct PackedResultSet {
    pub generation: i64,
    pub coverage: serde_json::Value,
    pub truncated: bool,
    pub entries: PackedEntries,
}

impl PackedResultSet {
    /// Expands the one entry `handle` names.
    pub fn entry(&self, handle: ResultHandle) -> Result<ResultEntry> {
        let index = handle.ordinal_usize() - 1;
        if index >= self.entries.len() {
            return Err(coded!(InvalidHandle, "ordinal outside result set").into());
        }
        let mut entry = self
            .entries
            .window(&handle.set.to_string(), index..index + 1)?;
        Ok(entry.remove(0))
    }
}

/// One cache's result-set database; the only writer path a read query uses.
pub struct ResultSetStore {
    pub conn: Connection,
    deadline: Option<QueryDeadline>,
}

impl ResultSetStore {
    /// Opens the result database for explicit maintenance without a query budget.
    pub fn open(cache: &Path) -> Result<Self> {
        Self::open_inner(cache, None)
    }

    /// Opens the result database with the query's original absolute deadline.
    pub fn open_with_deadline(cache: &Path, deadline: &QueryDeadline) -> Result<Self> {
        ensure_live(Some(deadline))?;
        Self::open_inner(cache, Some(deadline.clone()))
    }

    fn open_inner(cache: &Path, deadline: Option<QueryDeadline>) -> Result<Self> {
        ensure_live(deadline.as_ref())?;
        std::fs::create_dir_all(cache).context("create result cache directory")?;
        ensure_live(deadline.as_ref())?;
        let conn =
            Connection::open(cache.join(RESULTS_DATABASE)).context("open result-set database")?;
        let store = Self { conn, deadline };
        match &store.deadline {
            Some(deadline) => {
                ensure_live(Some(deadline))?;
                let handler_deadline = deadline.clone();
                store
                    .conn
                    .progress_handler(SQL_CHECK_STEPS, Some(move || handler_deadline.expired()))?;
            }
            None => store.conn.busy_timeout(MAINTENANCE_BUSY_TIMEOUT)?,
        }
        result_set_schema::prepare(&store.conn, store.deadline.as_ref())?;
        Ok(store)
    }

    /// Persists at most [`MAX_HITS`] entries and evicts the oldest sets past
    /// [`MAX_SETS`]. Entries that do not fit are counted in the coverage.
    pub fn save(&self, set: StoredResultSet) -> Result<String> {
        self.ensure_live()?;
        let StoredResultSet {
            generation,
            coverage,
            truncated,
            hits,
        } = set;
        let (payload, _) = encode_bounded(hits.len().min(MAX_HITS), |keep| {
            self.ensure_live()?;
            let mut coverage = coverage.clone();
            let omitted = hits[keep..].iter().map(matched_hits).sum();
            record_omitted_hits(&mut coverage, omitted);
            Ok(PackedResultSet {
                generation,
                coverage,
                truncated: truncated || keep < hits.len(),
                entries: PackedEntries::pack(hits[..keep].iter()),
            })
        })?;
        drop(hits);
        self.ensure_live()?;
        let tx = execute_sql(&self.conn, self.deadline.as_ref(), || {
            rusqlite::Transaction::new_unchecked(
                &self.conn,
                rusqlite::TransactionBehavior::Immediate,
            )
        })?;
        let time = now();
        let expired = execute_sql(&self.conn, self.deadline.as_ref(), || {
            tx.execute("DELETE FROM result_sets WHERE expires<=?1", [time])
        })?;
        let mut id = ResultSetId::generate().to_string();
        while execute_sql(&self.conn, self.deadline.as_ref(), || {
            tx.query_row("SELECT 1 FROM result_sets WHERE id=?1", [&id], |_| Ok(()))
                .optional()
        })?
        .is_some()
        {
            id = ResultSetId::generate().to_string();
        }
        execute_sql(&self.conn, self.deadline.as_ref(), || {
            tx.execute(
                "INSERT INTO result_sets(id,created,expires,payload) VALUES(?1,?2,?3,?4)",
                params![id, time, time + TTL_SECONDS, payload],
            )
        })?;
        let evicted = execute_sql(&self.conn, self.deadline.as_ref(), || {
            tx.execute(
                "DELETE FROM result_sets WHERE id IN (
                    SELECT id FROM result_sets WHERE id<>?1
                    ORDER BY created DESC,id DESC LIMIT -1 OFFSET ?2)",
                params![id, MAX_SETS as i64 - 1],
            )
        })?;
        commit(&self.conn, self.deadline.as_ref(), tx)?;
        if expired + evicted > 0 {
            self.return_free_pages();
        }
        Ok(id)
    }

    /// Best effort after commit: a busy or expiring vacuum leaves pages for inserts to reuse.
    fn return_free_pages(&self) {
        let _ = self.conn.busy_timeout(busy_slice(self.deadline.as_ref()));
        // Each step frees one page, so the pragma runs to completion.
        let _ = (|| -> rusqlite::Result<()> {
            let mut vacuum = self.conn.prepare(&format!(
                "PRAGMA incremental_vacuum({VACUUM_PAGES_PER_SAVE})"
            ))?;
            let mut steps = vacuum.query([])?;
            while steps.next()?.is_some() {}
            Ok(())
        })();
    }

    /// Loads a set with every entry expanded.
    pub fn load(&self, id: &str) -> Result<StoredResultSet> {
        let set = self.load_packed(id)?;
        Ok(StoredResultSet {
            generation: set.generation,
            hits: set.entries.window(id, 0..set.entries.len())?,
            coverage: set.coverage,
            truncated: set.truncated,
        })
    }

    /// Loads a set whose entries expand on demand.
    pub fn load_packed(&self, id: &str) -> Result<PackedResultSet> {
        self.ensure_live()?;
        let id = ResultSetId::parse(id)
            .with_coded_context(|| {
                coded!(InvalidHandle, "expected immutable result-set identifier")
            })?
            .to_string();
        let row: Option<(i64, Vec<u8>)> = execute_sql(&self.conn, self.deadline.as_ref(), || {
            self.conn
                .query_row(
                    "SELECT expires,payload FROM result_sets WHERE id=?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
        })?;
        self.ensure_live()?;
        let Some((expires, payload)) = row else {
            return Err(coded!(
                ExpiredResult,
                "result set expired or was evicted; search again"
            )
            .into());
        };
        if expires <= now() {
            return Err(coded!(ExpiredResult, "result set expired; search again").into());
        }
        self.ensure_live()?;
        let set = decode(&payload)?;
        self.ensure_live()?;
        Ok(set)
    }

    fn ensure_live(&self) -> Result<()> {
        ensure_live(self.deadline.as_ref())
    }
}

fn busy_slice(deadline: Option<&QueryDeadline>) -> Duration {
    deadline.map_or(MAINTENANCE_BUSY_TIMEOUT, |deadline| {
        deadline.cap(SQL_BUSY_SLICE)
    })
}

/// Commits `tx` within one busy slice of the remaining budget.
fn commit(
    conn: &Connection,
    deadline: Option<&QueryDeadline>,
    tx: rusqlite::Transaction<'_>,
) -> Result<()> {
    ensure_live(deadline)?;
    conn.busy_timeout(busy_slice(deadline))
        .context("set result-set commit timeout")?;
    tx.commit()
        .map_err(|error| classify(deadline, error.into()))?;
    ensure_live(deadline)
}

fn classify(deadline: Option<&QueryDeadline>, error: IndexError) -> IndexError {
    match deadline {
        Some(deadline) if deadline.expired() => error
            .wrap_coded(|| coded!(TimedOut, "query deadline expired"))
            .into(),
        Some(deadline) => error.classify_deadline(deadline),
        None => error,
    }
}

fn ensure_live(deadline: Option<&QueryDeadline>) -> Result<()> {
    if deadline.is_some_and(QueryDeadline::expired) {
        return Err(coded!(TimedOut, "query deadline expired").into());
    }
    Ok(())
}

fn execute_sql<T>(
    conn: &Connection,
    deadline: Option<&QueryDeadline>,
    mut operation: impl FnMut() -> rusqlite::Result<T>,
) -> Result<T> {
    let Some(deadline) = deadline else {
        return operation().context("execute result-set SQL");
    };
    loop {
        ensure_live(Some(deadline))?;
        conn.busy_timeout(deadline.cap(SQL_BUSY_SLICE))
            .map_err(|error| {
                IndexError::from(error)
                    .context("set bounded result-set SQL timeout")
                    .classify_deadline(deadline)
            })?;
        match operation() {
            Ok(value) => {
                ensure_live(Some(deadline))?;
                return Ok(value);
            }
            Err(error) if is_sqlite_busy(&error) => {
                ensure_live(Some(deadline))?;
                let pause = deadline.cap(BUSY_RETRY_PAUSE);
                if pause.is_zero() {
                    return Err(coded!(TimedOut, "query deadline expired").into());
                }
                thread::sleep(pause);
            }
            Err(error) => {
                return Err(IndexError::from(error)
                    .context("execute result-set SQL")
                    .classify_deadline(deadline));
            }
        }
    }
}

fn is_sqlite_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.code == rusqlite::ErrorCode::DatabaseBusy
    )
}

#[cfg(test)]
mod tests;
