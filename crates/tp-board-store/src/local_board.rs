//! SQLite-backed board state, serialized mutations, and immutable evidence.

mod board_authority;
mod board_database;
mod board_evidence;
mod board_feed;
mod board_lifecycle;
mod board_queries;
mod board_query_deadline;
mod board_writes;
mod mutation_dispatch;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::board_config::BoardConfig;
#[cfg(test)]
use board_authority::authority_for;
use board_authority::{write_grant, write_revoke};
pub use board_database::SCHEMA_VERSION;
#[doc(hidden)]
pub use board_database::seed_storage_schema;
pub(super) use board_evidence::{can_accept, insert_entry, insert_event, require_plan};
use board_writes::board_receipts::{is_dedupable, receipt_current, request_dedupe_key};
use tp_board_domain::{
    BoardBackend,
    board_actor::{BoardActor, BoardRecipient},
    board_ids::{BoardRef, EntryId, EventSeq, PlanId, PlanRevision, RepoKey, TaskId, extract_refs},
    board_protocol::{
        AuthorityRole, AuthoritySource, BOARD_API, BOARD_WRITE_RECEIPT_RETENTION_SECS, BoardChange,
        BoardError, BoardErrorCode, BoardOp, BoardReceipt, BoardReceiptState, BoardReply,
        BoardRequest, BoardRequestKey, BoardResult, CommitLinkGaps, CommitLinkResult, EntryRecord,
        EventRecord, FeedbackVia, LinkedCommit, ProgressInput, ReadScope, RepoRegistration,
        ReviewVerdict, RevisionSource, SessionRecord, WorkerAddress,
    },
    board_vocabulary::EntryKind,
};
use tp_kernel::request_context::{ActorOrigin, HarnessLabel};

pub struct LocalBoard {
    conn: Connection,
    reader: Option<Connection>,
    path: PathBuf,
    claim_ttl_secs: i64,
    panic_after_write: bool,
}

impl BoardBackend for LocalBoard {
    fn handle(&mut self, request: &BoardRequest) -> Result<BoardReply, BoardError> {
        self.dispatch(request, false)
    }
    fn import_feedback(&mut self, request: &BoardRequest) -> Result<BoardReply, BoardError> {
        request.validate_feedback_import()?;
        self.dispatch(request, true)
    }
    fn max_seq(&self) -> Result<EventSeq, BoardError> {
        max_seq(self.reader.as_ref().unwrap_or(&self.conn))
    }
    fn commit_link_gaps(
        &self,
        repo_key: &RepoKey,
        commits: &[LinkedCommit],
    ) -> Result<CommitLinkGaps, BoardError> {
        board_queries::commit_link_gaps::commit_link_gaps(
            self.reader.as_ref().unwrap_or(&self.conn),
            repo_key,
            commits,
        )
    }
    fn linked_commit_oids(
        &self,
        repo_key: &RepoKey,
        oids: &[tp_kernel::identity::GitOid],
    ) -> Result<std::collections::BTreeSet<tp_kernel::identity::GitOid>, BoardError> {
        board_queries::linked_oid_reads::linked_commit_oids(
            self.reader.as_ref().unwrap_or(&self.conn),
            repo_key,
            oids,
        )
    }
}

#[derive(Clone)]
pub(super) struct WriteContext {
    pub actor_id: i64,
    pub actor: BoardActor,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub now: i64,
    pub seq: EventSeq,
    pub claim_ttl_secs: i64,
    pub via: Option<FeedbackVia>,
    pub origin: Option<ActorOrigin>,
    pub authority: Option<AuthoritySource>,
}

impl WriteContext {
    pub(crate) fn with_authority(&self, source: AuthoritySource) -> Self {
        Self {
            authority: Some(source),
            ..self.clone()
        }
    }
    fn change_reply(
        &self,
        entry: EntryId,
        plan: Option<PlanId>,
        revision: Option<PlanRevision>,
        task: Option<TaskId>,
    ) -> BoardReply {
        self.reply_at(self.seq, entry, plan, revision, task)
    }

    /// A receipt for an in-place refresh points at an existing event
    /// sequence rather than the unwritten next one.
    fn change_reply_at(
        &self,
        seq: EventSeq,
        entry: EntryId,
        plan: Option<PlanId>,
        task: Option<TaskId>,
    ) -> BoardReply {
        self.reply_at(seq, entry, plan, None, task)
    }

    fn reply_at(
        &self,
        seq: EventSeq,
        entry: EntryId,
        plan: Option<PlanId>,
        revision: Option<PlanRevision>,
        task: Option<TaskId>,
    ) -> BoardReply {
        BoardReply::new(
            "local",
            BoardResult::Change(Box::new(BoardChange {
                entry,
                seq,
                plan,
                revision,
                task,
                transferred_to: None,
                deduplicated: false,
            })),
        )
    }
}

pub(super) struct EntryDraft {
    pub plan_id: Option<PlanId>,
    pub kind: EntryKind,
    pub body: String,
    pub to_whom: Option<BoardRecipient>,
    pub supersedes: Option<EntryId>,
    pub repo_key: Option<RepoKey>,
    pub state: Option<String>,
}

pub(super) fn actor_from_row(
    row: &rusqlite::Row<'_>,
    offset: usize,
) -> rusqlite::Result<BoardActor> {
    let harness: String = row.get(offset + 2)?;
    let harness = HarnessLabel::parse(&harness).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(offset + 2, rusqlite::types::Type::Text, e.into())
    })?;
    Ok(BoardActor {
        user: row.get(offset)?,
        host: row.get(offset + 1)?,
        harness,
        session: row.get(offset + 3)?,
    })
}

pub(super) fn delegated_actor_from_row(
    row: &rusqlite::Row<'_>,
    offset: usize,
) -> rusqlite::Result<Option<BoardActor>> {
    let user: Option<String> = row.get(offset)?;
    let host: Option<String> = row.get(offset + 1)?;
    let harness: Option<String> = row.get(offset + 2)?;
    let session: Option<String> = row.get(offset + 3)?;
    match (user, host, harness, session) {
        (Some(user), Some(host), Some(harness), Some(session)) => {
            let harness = HarnessLabel::parse(&harness).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    offset + 2,
                    rusqlite::types::Type::Text,
                    e.into(),
                )
            })?;
            Ok(Some(BoardActor {
                user,
                host,
                harness,
                session,
            }))
        }
        (None, None, None, None) => Ok(None),
        _ => Err(rusqlite::Error::FromSqlConversionFailure(
            offset,
            rusqlite::types::Type::Null,
            "claim delegation references a missing actor".into(),
        )),
    }
}

pub(super) fn read_entry(conn: &Connection, id: EntryId) -> Result<EntryRecord, BoardError> {
    board_queries::board_reads::entry(conn, id)
}

/// Constraint violations and datatype mismatches classify as invalid state;
/// too-big storage keeps its distinct body code for CLI callers. Only
/// contention maps to the locked code; corrupt, not-a-database, and other
/// storage failures stay transient so the outbox keeps them pending.
pub fn sqlite_board_code(error: &rusqlite::Error) -> BoardErrorCode {
    match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
            BoardErrorCode::DatabaseLocked
        }
        Some(rusqlite::ErrorCode::ConstraintViolation | rusqlite::ErrorCode::TypeMismatch) => {
            BoardErrorCode::InvalidState
        }
        Some(rusqlite::ErrorCode::TooBig) => BoardErrorCode::InvalidBody,
        _ => BoardErrorCode::BoardUnavailable,
    }
}

/// Classifies a board or SQLite storage error into its `BoardErrorCode`.
pub fn classify_store_error(error: &(dyn std::error::Error + 'static)) -> Option<BoardErrorCode> {
    if let Some(typed) = store_board_error_in_chain(error) {
        return Some(typed.code);
    }
    if let Some(code) = BoardErrorCode::from_error_chain(error) {
        return Some(code);
    }
    if let Some(code) = store_coded_error_in_chain(error) {
        return Some(code);
    }
    sqlite_error_in_chain(error).map(sqlite_board_code)
}

/// Converts a typed failure carrying board, coded, or SQLite errors into a `BoardError`.
pub fn store_error_from_failure<E: tp_kernel::coded_error::CodedFailure + 'static>(
    error: &E,
) -> BoardError {
    let as_error: &(dyn std::error::Error + 'static) = error;
    if let Some(store) = as_error.downcast_ref::<crate::board_store_error::BoardStoreError>() {
        return store.to_board_error();
    }
    if let Some(typed) = store_board_error_in_chain(as_error) {
        return typed.clone();
    }
    if let Some(coded) = error.coded_error()
        && BoardErrorCode::from_code(coded.code()).is_some()
    {
        return BoardError::from_failure(coded);
    }
    if let Some(sqlite) = sqlite_error_in_chain(as_error) {
        return BoardError::new(
            sqlite_board_code(sqlite),
            tp_kernel::coded_error::format_chain(as_error),
        );
    }
    BoardError::from_failure(error)
}

fn store_board_error_in_chain<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a BoardError> {
    use crate::board_store_error::{BoardStoreError, downcast_boxed};
    let mut current: Option<&'a (dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = current {
        if let Some(typed) = downcast_boxed::<BoardError>(cause)
            .or_else(|| {
                downcast_boxed::<BoardStoreError>(cause).and_then(BoardStoreError::board_error)
            })
            .or_else(|| {
                downcast_boxed::<tp_board_domain::BoardDomainError>(cause)
                    .and_then(tp_board_domain::BoardDomainError::board_error)
            })
        {
            return Some(typed);
        }
        current = cause.source();
    }
    None
}

fn store_coded_error_in_chain(error: &(dyn std::error::Error + 'static)) -> Option<BoardErrorCode> {
    use crate::board_store_error::{BoardStoreError, downcast_boxed};
    use tp_kernel::coded_error::CodedFailure;
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = current {
        let coded = downcast_boxed::<BoardStoreError>(cause)
            .and_then(CodedFailure::coded_error)
            .or_else(|| {
                downcast_boxed::<tp_runtime::runtime_error::RuntimeError>(cause)
                    .and_then(CodedFailure::coded_error)
            });
        if let Some(code) = coded.and_then(|coded| BoardErrorCode::from_code(coded.code())) {
            return Some(code);
        }
        current = cause.source();
    }
    None
}

fn sqlite_error_in_chain<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a rusqlite::Error> {
    use crate::board_store_error::{BoardStoreError, downcast_boxed};
    let mut current: Option<&'a (dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = current {
        if let Some(sqlite) = downcast_boxed::<rusqlite::Error>(cause).or_else(|| {
            downcast_boxed::<BoardStoreError>(cause).and_then(BoardStoreError::sqlite_error)
        }) {
            return Some(sqlite);
        }
        current = cause.source();
    }
    None
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used directly as Result::map_err(sql_error) callback"
)]
pub(super) fn sql_error(error: rusqlite::Error) -> BoardError {
    BoardError::new(sqlite_board_code(&error), error.to_string())
}
pub(super) fn invalid(code: BoardErrorCode, message: impl Into<String>) -> BoardError {
    BoardError::new(code, message)
}
pub(super) fn max_seq(conn: &Connection) -> Result<EventSeq, BoardError> {
    let seq: u64 = conn
        .query_row("SELECT COALESCE(MAX(seq),0) FROM events", [], |r| {
            row_number(r, 0)
        })
        .map_err(sql_error)?;
    Ok(EventSeq::new(seq))
}
pub fn unix_now() -> Result<i64, BoardError> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| invalid(BoardErrorCode::BoardUnavailable, e.to_string()))?
        .as_secs();
    i64::try_from(seconds).map_err(|e| invalid(BoardErrorCode::BoardUnavailable, e.to_string()))
}

fn lookup_actor(conn: &Connection, actor: &BoardActor) -> Result<Option<i64>, BoardError> {
    conn.query_row(
        "SELECT id FROM actors WHERE user=?1 AND host=?2 AND harness=?3 AND session=?4",
        params![
            actor.user,
            actor.host,
            actor.harness.as_str(),
            actor.session
        ],
        |row| row.get(0),
    )
    .optional()
    .map_err(sql_error)
}

fn insert_actor(tx: &Transaction<'_>, actor: &BoardActor) -> Result<i64, BoardError> {
    tx.execute(
        "INSERT OR IGNORE INTO actors(user,host,harness,session) VALUES(?1,?2,?3,?4)",
        params![
            actor.user,
            actor.host,
            actor.harness.as_str(),
            actor.session
        ],
    )
    .map_err(sql_error)?;
    tx.query_row(
        "SELECT id FROM actors WHERE user=?1 AND host=?2 AND harness=?3 AND session=?4",
        params![
            actor.user,
            actor.host,
            actor.harness.as_str(),
            actor.session
        ],
        |r| r.get(0),
    )
    .map_err(sql_error)
}

fn ensure_actor(tx: &Transaction<'_>, actor: &BoardActor, now: i64) -> Result<i64, BoardError> {
    let id = insert_actor(tx, actor)?;
    tx.execute(
        concat!(
            "INSERT INTO agent_sessions(actor_id,first_seen,last_seen) VALUES(?1,?2,?2) ",
            "ON CONFLICT(actor_id) DO UPDATE SET last_seen=excluded.last_seen"
        ),
        params![id, now],
    )
    .map_err(sql_error)?;
    Ok(id)
}

/// Ensures delegate rows without marking activity.
/// Delegation resolves a holder that may never have acted: a new session
/// row starts with `last_seen` 0 (never seen) and an existing row keeps
/// its stored value untouched.
fn ensure_actor_without_seen_bump(
    tx: &Transaction<'_>,
    actor: &BoardActor,
    now: i64,
) -> Result<i64, BoardError> {
    let id = insert_actor(tx, actor)?;
    tx.execute(
        "INSERT OR IGNORE INTO agent_sessions(actor_id,first_seen,last_seen) VALUES(?1,?2,0)",
        params![id, now],
    )
    .map_err(sql_error)?;
    Ok(id)
}

pub(super) fn sqlite_id(value: u64) -> Result<i64, BoardError> {
    i64::try_from(value).map_err(|_| {
        invalid(
            BoardErrorCode::InvalidReference,
            "number exceeds SQLite integer range",
        )
    })
}

pub(super) fn sqlite_u64(value: i64) -> Result<u64, BoardError> {
    u64::try_from(value)
        .map_err(|_| invalid(BoardErrorCode::BoardUnavailable, "negative stored number"))
}

pub(super) struct SqlU64(u64);

pub(super) fn sql_number(value: u64) -> SqlU64 {
    SqlU64(value)
}

impl rusqlite::ToSql for SqlU64 {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        let number = i64::try_from(self.0)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        Ok(rusqlite::types::ToSqlOutput::Owned(number.into()))
    }
}

pub(super) fn row_number(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(index)?;
    u64::try_from(value).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Integer,
            Box::new(e),
        )
    })
}
