//! Bounded workspace snapshots retain immutable entries independently of member caches.
mod coverage_lines;
mod index_progress_source;
mod packed_workspace_set;
mod store_recovery;
use super::member_root::{GIT_PROBE_TIMEOUT, MemberRoot, linked_root_of_member};
use crate::cli_errors::{CodedContext, ErrorCodeExt, classify_deadline};
use anyhow::{Result, bail, ensure};
use coverage_lines::{compact_coverage, mark_worktree_differs, member_coverage_summary};
pub(super) use index_progress_source::IndexProgressSource;
pub(crate) use packed_workspace_set::PackedWorkspaceSet;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
pub(crate) use store_recovery::keep_wal_on_close;
use store_recovery::{STORE_NAME, discard, is_damaged, scan_rows};
use tp_index::{
    results::{self, HitDetail, ResultEntry},
    store::Store,
};
use tp_kernel::{
    identity::{ResultCursor, ResultHandle, ResultSetId},
    output_format::OutputFormat,
    path_codec::{decode_path, encode_path},
};
use tp_runtime::workspace_config::WorkspaceConfig;
use tp_runtime::{output::OutputBudget, query_deadline::QueryDeadline};

const WORKSPACE_SQL_BUSY_SLICE: Duration = Duration::from_millis(25);
const WORKSPACE_BUSY_RETRY_PAUSE: Duration = Duration::from_millis(3);
const WORKSPACE_PROGRESS_STEPS: i32 = 4_096;
/// Bump on any change to the `workspace_results` layout or identifier format.
const WORKSPACE_RESULT_SCHEMA_VERSION: i64 = 3;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MemberSnapshot {
    pub name: String,
    pub root: String,
    pub cache: String,
    pub device: u64,
    pub inode: u64,
    pub index_identity: String,
    pub generation: i64,
    pub coverage: Value,
    /// Worktree label when the owning root is a linked worktree of the member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// The parent member index that answered for a warming worktree; follow-ups
    /// reopen that same view even after the worktree publishes its own index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_index: Option<ParentIndexRecord>,
}

/// Root and cache of the parent member index a worktree result was served from.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ParentIndexRecord {
    pub root: String,
    pub cache: String,
}
impl MemberSnapshot {
    pub fn capture(
        member: &MemberRoot,
        store: &Store,
        cache: &Path,
        generation: i64,
    ) -> Result<Self> {
        member.verify_identity()?;
        let identity = member.identity.as_ref().with_coded_context(|| {
            coded!(MemberUnavailable, "original root identity is missing")
        })?;
        let deadline = store.query_deadline();
        let check_deadline = || -> Result<()> {
            if deadline.is_some_and(QueryDeadline::expired) {
                bail!(coded!(TimedOut, "query deadline expired"));
            }
            Ok(())
        };
        check_deadline()?;
        if let Err(error) = std::fs::create_dir_all(cache) {
            let error = tp_index::store::index_cache_unavailable(cache, error.into());
            check_deadline()?;
            return Err(error.into());
        }
        check_deadline()?;
        let canonical_cache = match cache.canonicalize() {
            Ok(cache) => cache,
            Err(error) => {
                let error = tp_index::store::index_cache_unavailable(cache, error.into());
                check_deadline()?;
                return Err(error.into());
            }
        };
        check_deadline()?;
        let index_identity = store
            .conn
            .query_row("SELECT value FROM meta WHERE key='index_epoch'", [], |r| {
                r.get(0)
            })
            .optional()?
            .unwrap_or_else(|| "unpublished".to_owned());
        Ok(Self {
            name: member.name().to_owned(),
            root: encode_path(&member.root),
            cache: encode_path(&canonical_cache),
            device: identity.device,
            inode: identity.inode,
            index_identity,
            generation,
            coverage: serde_json::to_value(store.coverage()?)?,
            worktree: member.worktree.clone(),
            parent_index: (store.index_root() != store.root).then(|| ParentIndexRecord {
                root: encode_path(store.index_root()),
                cache: encode_path(store.index_cache()),
            }),
        })
    }
    /// The owning member with the recorded root; a worktree owner must still be
    /// a linked worktree of its configured member.
    pub fn member_root(&self, config: &WorkspaceConfig) -> Result<MemberRoot> {
        let member = config
            .members
            .iter()
            .find(|member| member.name == self.name)
            .with_coded_context(|| {
                coded!(MemberUnavailable, "result owner was removed from workspace")
            })?;
        if self.worktree.is_none() {
            ensure!(
                encode_path(&member.root) == self.root,
                coded!(MemberUnavailable, "result owner path changed")
            );
            return Ok(MemberRoot::configured(member));
        }
        let root = decode_path(&self.root)?;
        let root = linked_root_of_member(member, &root, GIT_PROBE_TIMEOUT)
            .with_coded_context(|| coded!(MemberUnavailable, "result owner is missing"))?;
        let mut owner = MemberRoot::linked(member, root)?;
        owner.is_home = true;
        Ok(owner)
    }
    /// Reopens the owner's index query-only; it must be the same index database.
    pub fn open(&self, config: &WorkspaceConfig, deadline: &QueryDeadline) -> Result<Store> {
        let member = self.member_root(config)?;
        let metadata = member
            .root
            .metadata()
            .with_coded_context(|| coded!(MemberUnavailable, "result owner is missing"))?;
        ensure!(
            metadata.dev() == self.device
                && metadata.ino() == self.inode
                && member.root.canonicalize()? == member.root,
            coded!(MemberUnavailable, "result owner was replaced")
        );
        let cache = decode_path(&self.cache)?;
        if self.generation == 0 {
            // A path read can own immutable bytes without any graph publication.
            // Keep this owner unpublished even if the worktree indexes later.
            return Ok(
                Store::unpublished(&member.root, &cache)?.with_query_deadline(deadline.clone())
            );
        }
        let store = if let Some(parent) = &self.parent_index {
            ensure!(
                encode_path(&member.member.root) == parent.root,
                coded!(MemberUnavailable, "parent index owner changed")
            );
            let parent_cache = decode_path(&parent.cache)?;
            ensure!(
                parent_cache.join("index.sqlite3").is_file(),
                coded!(MemberUnavailable, "owning index was removed")
            );
            Store::open_read(&member.member.root, &parent_cache, deadline.clone())?
                .reading_from(&member.root, &cache)?
        } else {
            ensure!(
                cache.join("index.sqlite3").is_file(),
                coded!(MemberUnavailable, "owning index was removed")
            );
            Store::open_read(&member.root, &cache, deadline.clone())?
        };
        let current: Option<String> = store
            .conn
            .query_row("SELECT value FROM meta WHERE key='index_epoch'", [], |r| {
                r.get(0)
            })
            .optional()?;
        ensure!(
            current.as_ref() == Some(&self.index_identity),
            coded!(MemberUnavailable, "owning index was replaced")
        );
        Ok(store)
    }
    pub fn metadata(&self, workspace: &str) -> Value {
        let mut value = json!({"workspace":workspace,"member":self.name,"repository":self.root});
        if let Some(label) = &self.worktree {
            value["worktree"] = label.clone().into();
        }
        if self.parent_index.is_some() {
            value["served_from"] = format!("{} index", self.name).into();
        }
        value
    }
}

#[derive(Debug)]
pub struct OwnedEntry {
    pub owner: usize,
    pub member_rank: usize,
    pub entry: ResultEntry,
    /// The hit's file may differ between the worktree and the parent index that answered.
    pub worktree_differs: bool,
}
#[derive(Debug)]
pub struct WorkspaceSet {
    pub workspace: String,
    pub home: Option<String>,
    pub owners: Vec<MemberSnapshot>,
    pub coverage: Vec<Value>,
    pub hits: Vec<OwnedEntry>,
    pub truncated: bool,
    /// How an unselected query was scoped: `home (ws:all adds N members)` or
    /// `all (no home hits)`. Absent when the query named its scope.
    pub scope: Option<String>,
}

impl WorkspaceSet {
    /// File and member coverage refer to the whole set, even on a short page.
    pub(super) fn incomplete_miss(&self, total: usize) -> bool {
        total == 0
            && (self.truncated
                || self.coverage.iter().any(|row| {
                    row["partial"] == true
                        || row["truncated"] == true
                        || !matches!(row["state"].as_str(), Some("searched" | "parent_fallback"))
                }))
    }
}

pub struct WorkspaceResults {
    pub(super) conn: Connection,
    cache: PathBuf,
    deadline: QueryDeadline,
}
impl WorkspaceResults {
    /// Creates the private cache and its schema; runs once per coordinator start
    /// (or local command), never per request. A damaged store is replaced.
    pub fn create(cache: &Path, deadline: &QueryDeadline) -> Result<()> {
        let created = match Self::create_schema(cache, deadline) {
            Err(error) if is_damaged(&error) => {
                discard(cache).and_then(|()| Self::create_schema(cache, deadline))
            }
            created => created,
        };
        created.map_err(|error| {
            crate::cli_errors::index_cache_unavailable(cache, classify_db_error(deadline, error))
        })
    }

    fn create_schema(cache: &Path, deadline: &QueryDeadline) -> Result<()> {
        check_deadline(deadline)?;
        std::fs::create_dir_all(cache)?;
        std::fs::set_permissions(cache, std::fs::Permissions::from_mode(0o700))?;
        let mut conn = Connection::open(cache.join(STORE_NAME))
            .map_err(|error| classify_db_error(deadline, error.into()))?;
        install_deadline(&mut conn, deadline)?;
        execute_workspace_sql(&conn, deadline, || {
            conn.execute_batch(
                "PRAGMA synchronous=OFF; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;",
            )
        })?;
        ensure_workspace_schema(&conn, deadline)?;
        execute_workspace_sql(&conn, deadline, || scan_rows(&conn))?;
        keep_wal_on_close(&conn)?;
        check_deadline(deadline)?;
        Ok(())
    }
    /// Opens the store [`Self::create`] made, running no DDL unless the schema version changed.
    pub fn open(cache: &Path, deadline: &QueryDeadline) -> Result<Self> {
        match Self::open_existing(cache, deadline) {
            Err(error) if is_damaged(&error) => {
                Self::create(cache, deadline)?;
                Self::open_existing(cache, deadline)
            }
            opened => opened,
        }
    }

    fn open_existing(cache: &Path, deadline: &QueryDeadline) -> Result<Self> {
        check_deadline(deadline)?;
        let mut conn = Connection::open_with_flags(
            cache.join(STORE_NAME),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|error| {
            classify_db_error(
                deadline,
                anyhow::Error::new(error).with_coded_context(|| {
                    coded!(WorkspaceUnavailable, "workspace result store is missing")
                }),
            )
        })?;
        install_deadline(&mut conn, deadline)?;
        execute_workspace_sql(&conn, deadline, || {
            conn.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA journal_size_limit=4194304;")
        })?;
        keep_wal_on_close(&conn)?;
        ensure_workspace_schema(&conn, deadline)?;
        check_deadline(deadline)?;
        Ok(Self {
            conn,
            cache: cache.to_owned(),
            deadline: deadline.clone(),
        })
    }
    /// The absolute request budget used for all operations on this request's store handle.
    pub fn deadline(&self) -> &QueryDeadline {
        &self.deadline
    }
    /// Persists at most [`results::MAX_HITS`] entries and evicts the oldest sets
    /// with [`results::eviction_sql`]. Entries that do not fit are counted in their
    /// member's coverage row.
    pub fn save(&self, set: WorkspaceSet) -> Result<String> {
        check_deadline(&self.deadline)?;
        let (payload, _) =
            results::encode_bounded(set.hits.len().min(results::MAX_HITS), |keep| {
                Ok(PackedWorkspaceSet::pack(&set, keep))
            })?;
        drop(set);
        self.insert(&payload).map_err(|error| {
            if !is_damaged(&error) {
                return error;
            }
            // This connection still reads the damaged file, so only the next query
            // can use the replacement.
            match Self::create(&self.cache, &self.deadline) {
                Ok(()) => error.with_coded_context(|| {
                    coded!(
                        WorkspaceUnavailable,
                        "the workspace result store was damaged and has been replaced; rerun the query"
                    )
                }),
                Err(replacement) => replacement,
            }
        })
    }

    fn insert(&self, payload: &[u8]) -> Result<String> {
        check_deadline(&self.deadline)?;
        let tx = execute_workspace_sql(&self.conn, &self.deadline, || {
            rusqlite::Transaction::new_unchecked(
                &self.conn,
                rusqlite::TransactionBehavior::Immediate,
            )
        })?;
        execute_workspace_sql(&self.conn, &self.deadline, || {
            tx.execute(
                "DELETE FROM workspace_results WHERE expires<=?1",
                [results::now()],
            )
        })?;
        let mut id = ResultSetId::generate().to_string();
        while execute_workspace_sql(&self.conn, &self.deadline, || {
            tx.query_row("SELECT 1 FROM workspace_results WHERE id=?1", [&id], |_| {
                Ok(())
            })
            .optional()
        })?
        .is_some()
        {
            id = ResultSetId::generate().to_string();
        }
        execute_workspace_sql(&self.conn, &self.deadline, || {
            tx.execute(
                "INSERT INTO workspace_results VALUES(?1,?2,?3)",
                params![id, results::now() + 600, payload],
            )
        })?;
        execute_workspace_sql(&self.conn, &self.deadline, || {
            tx.execute(&results::eviction_sql("workspace_results"), [])
        })?;
        check_deadline(&self.deadline)?;
        // Retry COMMIT while RAII rollback remains available; after success, Drop sees autocommit.
        execute_workspace_sql(&self.conn, &self.deadline, || tx.execute_batch("COMMIT"))?;
        drop(tx);
        check_deadline(&self.deadline)?;
        Ok(id)
    }

    fn load_packed(&self, id: &str) -> Result<PackedWorkspaceSet> {
        check_deadline(&self.deadline)?;
        let id = ResultSetId::parse(id)
            .with_coded_context(|| coded!(InvalidHandle, "invalid set identifier"))?
            .to_string();
        let payload: Option<Vec<u8>> = execute_workspace_sql(&self.conn, &self.deadline, || {
            self.conn
                .query_row(
                    "SELECT payload FROM workspace_results WHERE id=?1 AND expires>?2",
                    params![&id, results::now()],
                    |r| r.get(0),
                )
                .optional()
        })?;
        check_deadline(&self.deadline)?;
        let payload = payload.with_coded_context(|| {
            coded!(
                ExpiredResult,
                "workspace result expired or was evicted; search again"
            )
        })?;
        let set = PackedWorkspaceSet::decode(&payload)?;
        check_deadline(&self.deadline)?;
        Ok(set)
    }

    #[cfg(test)]
    pub fn load(&self, id: &str) -> Result<WorkspaceSet> {
        let set = self.load_packed(id)?;
        let entries = 0..set.entries.len();
        set.into_window(id, entries)
    }

    /// The set `handle` names, holding only that entry, at the returned index.
    pub fn entry(&self, handle: &str) -> Result<(WorkspaceSet, usize)> {
        let handle: ResultHandle = handle.parse()?;
        let id = handle.set.to_string();
        let set = self.load_packed(&id)?;
        let index = handle.ordinal_usize() - 1;
        ensure!(
            index < set.entries.len(),
            coded!(InvalidHandle, "ordinal outside result set")
        );
        Ok((set.into_window(&id, index..index + 1)?, 0))
    }

    pub fn more(&self, cursor: &str, limit: usize, budget: &OutputBudget) -> Result<String> {
        let cursor: ResultCursor = cursor.parse()?;
        self.page(
            &cursor.set.to_string(),
            cursor.offset_usize(),
            limit,
            budget,
        )
    }
    pub fn page(
        &self,
        id: &str,
        offset: usize,
        limit: usize,
        budget: &OutputBudget,
    ) -> Result<String> {
        let packed = self.load_packed(id)?;
        let total = packed.entries.len();
        ensure!(
            offset <= total,
            coded!(InvalidCursor, "offset outside result set")
        );
        let available = total - offset;
        let max_count = available.min(limit).min(budget.limit);
        // Only this page's entries are expanded; `set.hits[0]` is the hit at `offset`.
        let mut set = packed.into_window(id, offset..offset + max_count)?;
        check_deadline(&self.deadline)?;
        refresh_index_progress(&mut set, &self.deadline)?;
        let mut text = self.fit_page(&set, total, id, offset, limit, budget)?;
        if budget.format == OutputFormat::Lines {
            results::result_lines::append_lanes(&mut text, &Value::Array(set.coverage));
        }
        Ok(text)
    }

    /// Fits the leading hits of `set`, the window at `offset` of a set of `total`.
    fn fit_page(
        &self,
        set: &WorkspaceSet,
        total: usize,
        id: &str,
        offset: usize,
        limit: usize,
        budget: &OutputBudget,
    ) -> Result<String> {
        let available = total - offset;
        let max_count = set.hits.len();
        let mut coverage_line = match &set.scope {
            Some(scope) => format!("{}; scope {scope}", member_coverage_summary(&set.coverage)),
            None => member_coverage_summary(&set.coverage),
        };
        if set.incomplete_miss(total) {
            coverage_line.push_str("; absence=not_proven");
        } else if total == 0 {
            coverage_line.push_str(&filter_diagnoses(&set.owners));
        }
        let render_detail = |count: usize, detail: HitDetail| -> Result<String> {
            check_deadline(&self.deadline)?;
            match budget.format {
                OutputFormat::Json => Ok(budget.encode(&page_value(
                    set,
                    &PageCursor { id, offset, total },
                    count,
                    detail,
                )?)?),
                OutputFormat::Lines => {
                    let cursor = results::result_lines::next_cursor(id, offset, count, total);
                    let next = cursor.as_deref().map(|cursor| {
                        results::result_lines::more_command(cursor, offset, count, limit)
                    });
                    let text = results::result_lines::page_text(
                        set.hits[..count].iter().map(|owned| {
                            (Some(set.owners[owned.owner].name.as_str()), &owned.entry)
                        }),
                        detail,
                        &coverage_line,
                        next.as_ref(),
                        set.truncated,
                    );
                    Ok(mark_worktree_differs(text, &set.hits[..count]))
                }
            }
        };
        if let Some(text) = results::snippet_page(max_count, budget, render_detail)? {
            return Ok(text);
        }
        let render = |count: usize, names: bool| {
            let detail = HitDetail {
                names,
                snippets: false,
            };
            render_detail(count, detail)
        };
        for names in [false, true] {
            let low = results::largest_fitting(max_count, |count| {
                render(count, names).map(|text| budget.fits(&text))
            })?;
            if low > 0 {
                let named = render(low, true)?;
                if budget.fits(&named) {
                    return Ok(named);
                }
                return render(low, names);
            }
        }
        if available == 0 {
            let text = render(0, false)?;
            if budget.fits(&text) {
                return Ok(text);
            }
        }
        bail!(coded!(
            BudgetTooSmall,
            "workspace coverage and one result do not fit"
        ));
    }
}

fn check_deadline(deadline: &QueryDeadline) -> Result<()> {
    if deadline.expired() {
        bail!(coded!(TimedOut, "query deadline expired"));
    }
    Ok(())
}

/// Drops and recreates `workspace_results` when its `user_version` is stale.
fn ensure_workspace_schema(conn: &Connection, deadline: &QueryDeadline) -> Result<()> {
    let version: i64 = execute_workspace_sql(conn, deadline, || {
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
    })?;
    if version == WORKSPACE_RESULT_SCHEMA_VERSION {
        return Ok(());
    }
    let tx = execute_workspace_sql(conn, deadline, || {
        rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
    })?;
    let current: i64 = execute_workspace_sql(conn, deadline, || {
        tx.query_row("PRAGMA user_version", [], |row| row.get(0))
    })?;
    if current != WORKSPACE_RESULT_SCHEMA_VERSION {
        execute_workspace_sql(conn, deadline, || {
            tx.execute_batch(&format!(
                "DROP TABLE IF EXISTS workspace_results;
                 CREATE TABLE workspace_results(id TEXT PRIMARY KEY, expires INTEGER NOT NULL, payload BLOB NOT NULL);
                 PRAGMA user_version={WORKSPACE_RESULT_SCHEMA_VERSION};"
            ))
        })?;
    }
    execute_workspace_sql(conn, deadline, || tx.execute_batch("COMMIT"))?;
    drop(tx);
    Ok(())
}

fn refresh_index_progress(set: &mut WorkspaceSet, deadline: &QueryDeadline) -> Result<()> {
    check_deadline(deadline)?;
    for owner in &mut set.owners {
        if let Some(coverage) = owner.coverage.as_object_mut() {
            coverage.remove("index_progress");
            coverage.remove("index_progress_source");
        }
    }
    for coverage in &mut set.coverage {
        let source = coverage
            .get("index_progress_source")
            .cloned()
            .and_then(|value| serde_json::from_value::<IndexProgressSource>(value).ok());
        if let Some(values) = coverage.as_object_mut() {
            values.remove("index_progress");
            values.remove("index_progress_source");
        }
        let Some(source) = source else {
            continue;
        };
        check_deadline(deadline)?;
        let progress = source.read();
        check_deadline(deadline)?;
        if let (Some(progress), Some(values)) = (progress, coverage.as_object_mut()) {
            values.insert("index_progress".into(), serde_json::to_value(progress)?);
        }
    }
    check_deadline(deadline)
}

fn install_deadline(connection: &mut Connection, deadline: &QueryDeadline) -> Result<()> {
    check_deadline(deadline)?;
    connection.busy_timeout(deadline.cap(WORKSPACE_SQL_BUSY_SLICE))?;
    let progress_deadline = deadline.clone();
    connection.progress_handler(
        WORKSPACE_PROGRESS_STEPS,
        Some(move || progress_deadline.expired()),
    )?;
    check_deadline(deadline)
}

fn classify_db_error(deadline: &QueryDeadline, error: anyhow::Error) -> anyhow::Error {
    let error = classify_deadline(deadline, error);
    if deadline.expired() && !tp_kernel::coded_error::ErrorCode::TimedOut.is_code_of(&error) {
        error.with_coded_context(|| coded!(TimedOut, "query deadline expired"))
    } else {
        error
    }
}

fn execute_workspace_sql<T>(
    connection: &Connection,
    deadline: &QueryDeadline,
    mut operation: impl FnMut() -> rusqlite::Result<T>,
) -> Result<T> {
    loop {
        check_deadline(deadline)?;
        connection
            .busy_timeout(deadline.cap(WORKSPACE_SQL_BUSY_SLICE))
            .map_err(|error| classify_db_error(deadline, error.into()))?;
        match operation() {
            Ok(value) => {
                check_deadline(deadline)?;
                return Ok(value);
            }
            Err(error) if is_sqlite_busy(&error) => {
                check_deadline(deadline)?;
                let pause = deadline.cap(WORKSPACE_BUSY_RETRY_PAUSE);
                if pause.is_zero() {
                    check_deadline(deadline)?;
                    bail!(coded!(TimedOut, "query deadline expired"));
                }
                thread::sleep(pause);
            }
            Err(error) => return Err(classify_db_error(deadline, error.into())),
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

/// Where a page starts in its stored set.
struct PageCursor<'a> {
    id: &'a str,
    offset: usize,
    total: usize,
}

fn page_value(
    set: &WorkspaceSet,
    cursor: &PageCursor<'_>,
    count: usize,
    detail: HitDetail,
) -> Result<Value> {
    let mut hits = Vec::with_capacity(count);
    for owned in &set.hits[..count] {
        let owner = &set.owners[owned.owner];
        let root = decode_path(&owner.root)?;
        let mut entry = results::compact_entry(&owned.entry, &root, Some(&owner.name), detail)?;
        if entry.is_object() {
            entry["member"] = owner.name.clone().into();
            if !matches!(&owned.entry, ResultEntry::LiveSource(_)) {
                entry["member_rank"] = owned.member_rank.into();
            }
            if owned.worktree_differs {
                entry["differs"] = true.into();
            }
        }
        hits.push(entry);
    }
    let next = results::result_lines::next_cursor(cursor.id, cursor.offset, count, cursor.total);
    let mut page = json!({
        "workspace": set.workspace,
        "home": set.home,
        "scope": set.scope,
        "coverage": compact_coverage(&set.coverage),
        "hits": hits,
        "next": next,
        "truncated": set.truncated,
        "tokenizer": "o200k_base"
    });
    if set.incomplete_miss(cursor.total) {
        page["absence"] = "not_proven".into();
    }
    Ok(page)
}

/// `; MEMBER[, MEMBER]: DIAGNOSIS` for each distinct zero-hit filter explanation.
fn filter_diagnoses(owners: &[MemberSnapshot]) -> String {
    let mut grouped: Vec<(&str, Vec<&str>)> = Vec::with_capacity(owners.len());
    for owner in owners {
        let Some(diagnosis) = owner.coverage["filter_diagnosis"].as_str() else {
            continue;
        };
        match grouped.iter_mut().find(|(known, _)| *known == diagnosis) {
            Some((_, members)) => members.push(&owner.name),
            None => grouped.push((diagnosis, vec![&owner.name])),
        }
    }
    let mut text = String::new();
    for (diagnosis, members) in grouped {
        text.push_str(&format!("; {}: {diagnosis}", members.join(", ")));
    }
    text
}

#[cfg(test)]
mod tests;
