//! Exact-task detail reads with bounded claim, entry, and commit evidence.

use super::{
    BoardError, BoardErrorCode, Connection, EntryId, WriteContext, entry, invalid, params,
    row_number, sql_error, sql_number, task_lineage,
};
use crate::local_board::board_queries::collection_nested::{TASK_SELECT, task_row};
use crate::local_board::board_queries::{board_commits, claim_evidence};
use rusqlite::OptionalExtension;
use std::collections::BTreeMap;
use tp_board_domain::board_ids::{EventSeq, TaskId};
use tp_board_domain::board_protocol::{ClaimRecord, EntryRecord, LinkedCommit, TaskView};

const TASK_ENTRY_LIMIT: usize = 50;
const TASK_CLAIM_LIMIT: usize = 21;
const TASK_COMMIT_LIMIT: usize = 50;

pub(in crate::local_board) fn task_view(
    conn: &Connection,
    ctx: &WriteContext,
    task: TaskId,
) -> Result<TaskView, BoardError> {
    let through = crate::local_board::max_seq(conn)?;
    let task_row_result = conn
        .query_row(
            &format!("{TASK_SELECT} WHERE t.plan_id=?1 AND t.ordinal=?2 AND t.seq<=?3"),
            params![
                sql_number(task.plan.get()),
                sql_number(task.ordinal.get()),
                sql_number(through.get()),
            ],
            |row| Ok(task_row(row, task.plan)),
        )
        .optional()
        .map_err(sql_error)?;
    let task_record = task_row_result.transpose()?.ok_or_else(|| {
        invalid(
            BoardErrorCode::InvalidReference,
            format!("unknown task {task}"),
        )
    })?;

    let mut lineage = task_lineage::task_ids(conn, task)?;
    let canonical = task_lineage::canonical_task(conn, task)?;
    if let Some(position) = lineage.iter().position(|item| *item == canonical) {
        lineage.swap_remove(position);
        lineage.push(canonical);
    }
    let claims = load_task_claims(conn, ctx, &lineage, through)?;
    let questions = task_lineage::open_question_summary(conn, task, through)?;
    let entry_summary = load_task_entries(conn, task, through)?;
    let commits = load_task_commits(conn, &lineage)?;

    Ok(TaskView {
        task: task_record,
        current_claim: claims.current,
        claim_history: claims.history,
        entries: entry_summary.records,
        commits: commits.commits,
        open_questions: questions.count,
        oldest_open_question: questions.oldest,
        oldest_open_question_at: questions.oldest_at,
        latest_commit_at: commits.latest_at,
        through,
        server_now: ctx.now,
        claim_ttl_secs: ctx.claim_ttl_secs.max(0) as u64,
        claims_omitted: claims.omitted,
        entries_omitted: entry_summary.omitted,
        commits_omitted: commits.omitted,
    })
}

struct TaskClaimSummary {
    current: Option<ClaimRecord>,
    history: Vec<ClaimRecord>,
    omitted: usize,
}

fn load_task_claims(
    conn: &Connection,
    ctx: &WriteContext,
    lineage: &[TaskId],
    through: EventSeq,
) -> Result<TaskClaimSummary, BoardError> {
    let mut claims = Vec::with_capacity(lineage.len().min(TASK_CLAIM_LIMIT));
    let mut total_claims = 0usize;
    for lineage_task in lineage {
        let (mut task_claims, omitted) =
            claim_evidence::claims_for_task(conn, ctx, *lineage_task, through, TASK_CLAIM_LIMIT)?;
        total_claims = total_claims.saturating_add(task_claims.len().saturating_add(omitted));
        claims.append(&mut task_claims);
    }
    claims.sort_by(|left, right| {
        right
            .claimed_at
            .cmp(&left.claimed_at)
            .then_with(|| right.entry.get().cmp(&left.entry.get()))
    });
    claims.truncate(TASK_CLAIM_LIMIT);
    let mut question_cache = BTreeMap::new();
    for claim in &mut claims {
        let questions = match question_cache.get(&claim.task).copied() {
            Some(cached) => cached,
            None => {
                let fetched = claim_evidence::question_summary(conn, claim.task, through)?;
                question_cache.insert(claim.task, fetched);
                fetched
            }
        };
        claim_evidence::hydrate_claim_with_questions(conn, ctx, claim, questions)?;
    }
    let current_claim_index = claims.iter().position(|claim| claim.ended_at.is_none());
    let current = current_claim_index.map(|index| claims.remove(index));
    // Claim history is newest first and excludes the separately exposed active claim.
    let history_limit = TASK_CLAIM_LIMIT.saturating_sub(1);
    claims.truncate(history_limit);
    let retained_claims = claims.len() + usize::from(current.is_some());
    Ok(TaskClaimSummary {
        current,
        history: claims,
        omitted: total_claims.saturating_sub(retained_claims),
    })
}

struct TaskEntrySummary {
    records: Vec<EntryRecord>,
    omitted: usize,
}

struct TaskEntryRow {
    id: u64,
    total: u64,
}

fn load_task_entries(
    conn: &Connection,
    task: TaskId,
    through: EventSeq,
) -> Result<TaskEntrySummary, BoardError> {
    let mut statement = conn
        .prepare(task_lineage::TASK_ENTRIES_QUERY)
        .map_err(sql_error)?;
    let rows = statement
        .query_map(
            params![
                sql_number(task.plan.get()),
                sql_number(task.ordinal.get()),
                sql_number(through.get()),
                TASK_ENTRY_LIMIT as i64
            ],
            |row| {
                Ok(TaskEntryRow {
                    id: row_number(row, 0)?,
                    total: row_number(row, 1)?,
                })
            },
        )
        .map_err(sql_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql_error)?;
    let entries_total = rows.first().map_or(0, |row| row.total);
    let mut records = Vec::with_capacity(rows.len());
    for row in rows {
        records.push(entry(
            conn,
            EntryId::new(row.id).map_err(BoardError::from)?,
        )?);
    }
    let omitted = usize::try_from(entries_total)
        .map_err(|_| {
            invalid(
                BoardErrorCode::BoardUnavailable,
                "task entry count exceeds platform range",
            )
        })?
        .saturating_sub(records.len());
    Ok(TaskEntrySummary { records, omitted })
}

struct TaskCommitSummary {
    commits: Vec<LinkedCommit>,
    omitted: usize,
    latest_at: Option<i64>,
}

fn load_task_commits(
    conn: &Connection,
    lineage: &[TaskId],
) -> Result<TaskCommitSummary, BoardError> {
    let mut commits = Vec::with_capacity(lineage.len().min(TASK_COMMIT_LIMIT));
    let mut total_commits = 0usize;
    let mut latest_at = None;
    for lineage_task in lineage {
        let (mut task_commits, task_total, task_latest) =
            board_commits::linked_commits_for_task(conn, *lineage_task, TASK_COMMIT_LIMIT)?;
        total_commits = total_commits.saturating_add(task_total);
        latest_at = latest_at.max(task_latest);
        commits.append(&mut task_commits);
    }
    commits.sort_by_key(|commit| std::cmp::Reverse(commit.committed_at));
    commits.truncate(TASK_COMMIT_LIMIT);
    let omitted = total_commits.saturating_sub(commits.len());
    Ok(TaskCommitSummary {
        commits,
        omitted,
        latest_at,
    })
}
