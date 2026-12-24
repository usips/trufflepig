//! Session snapshots, append-only posts, and idempotent repository evidence.

use rusqlite::{Transaction, params};

use super::super::{
    AuthorityRole, AuthoritySource, BoardActor, BoardChange, BoardError, BoardErrorCode, BoardRef,
    BoardReply, BoardResult, CommitLinkResult, EntryDraft, EntryId, EntryKind, EventSeq,
    LinkedCommit, LocalBoard, OptionalExtension, Path, PlanId, ProgressInput, RepoKey,
    RepoRegistration, ReviewVerdict, SessionRecord, WorkerAddress, WriteContext, board_queries,
    insert_entry, insert_event, invalid, read_entry, require_plan, row_number, sql_error,
    sql_number, sqlite_u64,
};
use super::task_claims;

mod commit_link_authority;
mod commit_link_writes;
mod commit_unlink_writes;
mod repository_writes;

pub(in crate::local_board) use commit_link_writes::backfill_commit_claim_links;
pub(in crate::local_board) use commit_link_writes::{
    link_commit, link_commits, task_link_suppressed,
};
pub(in crate::local_board) use commit_unlink_writes::unlink_commit;
pub(in crate::local_board) use repository_writes::{
    forget_repo_path, record_scan, register_repo, settled_registration,
};
use tp_board_domain::board_actor::BoardRecipient;
use tp_board_domain::board_ids::TaskId;
use tp_board_domain::board_vocabulary::EntryText;

pub(in crate::local_board) fn hello(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    model: &str,
    effort: Option<&str>,
    worker: Option<&WorkerAddress>,
) -> Result<BoardReply, BoardError> {
    if let Some(worker) = worker {
        task_claims::bind_worker(tx, ctx, worker, model, effort)?;
    }
    tx.execute(
        "UPDATE agent_sessions SET model=?2,effort=?3,last_seen=?4,ended_at=NULL WHERE actor_id=?1",
        params![ctx.actor_id, model, effort, ctx.now],
    )
    .map_err(sql_error)?;
    let snapshot = WriteContext {
        actor_id: ctx.actor_id,
        actor: ctx.actor.clone(),
        model: Some(model.to_owned()),
        effort: effort.map(str::to_owned),
        now: ctx.now,
        seq: ctx.seq,
        claim_ttl_secs: ctx.claim_ttl_secs,
        via: None,
        origin: ctx.origin.clone(),
        authority: None,
    };
    let body = effort.map_or_else(|| model.to_owned(), |effort| format!("{model}/{effort}"));
    let entry = insert_entry(
        tx,
        &snapshot,
        &EntryDraft {
            plan_id: None,
            kind: EntryKind::Hello,
            body: body.clone(),
            to_whom: None,
            supersedes: None,
            repo_key: None,
            state: None,
        },
    )?;
    insert_event(
        tx,
        &snapshot,
        None,
        EntryKind::Hello,
        &entry.to_string(),
        None,
        &body,
    )?;
    let (cursor, first_seen, last_seen): (Option<i64>, i64, i64) = tx
        .query_row(
            "SELECT cursor_seq,first_seen,last_seen FROM agent_sessions WHERE actor_id=?1",
            [ctx.actor_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(sql_error)?;
    Ok(BoardReply::new(
        "local",
        BoardResult::Session(Box::new(SessionRecord {
            actor: ctx.actor.clone(),
            model: Some(model.to_owned()),
            effort: effort.map(str::to_owned),
            cursor: EventSeq::new(sqlite_u64(cursor.unwrap_or(0))?),
            first_seen,
            last_seen,
            worker: worker.cloned(),
        })),
    ))
}

#[expect(
    clippy::too_many_arguments,
    reason = "parameters mirror BoardOp::Post fields"
)]
pub(in crate::local_board) fn post(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    target: &BoardRef,
    kind: EntryKind,
    body: &EntryText,
    to: Option<&BoardRecipient>,
    supersedes: Option<EntryId>,
    progress: Option<&ProgressInput>,
    verdict: Option<&ReviewVerdict>,
    trusted_head: Option<&tp_kernel::identity::GitOid>,
) -> Result<BoardReply, BoardError> {
    let plan = validate_post_target(
        tx,
        target,
        supersedes,
        progress.is_some() || verdict.is_some(),
    )?;
    let to = to
        .map(|recipient| recipient.normalize_for_caller(&ctx.actor))
        .or_else(|| {
            if kind == EntryKind::Question
                && let BoardRef::Task(task) = target
            {
                return BoardRecipient::parse(&task.to_string()).ok();
            }
            None
        });
    if let Some(task) = to
        .as_ref()
        .and_then(|recipient| TaskId::parse(recipient.as_str()).ok())
    {
        super::task_writes::require_task(tx, task)?;
    }
    let entry = insert_entry(
        tx,
        ctx,
        &EntryDraft {
            plan_id: Some(plan),
            kind,
            body: body.as_str().to_owned(),
            to_whom: to.clone(),
            supersedes,
            repo_key: None,
            state: None,
        },
    )?;
    if let BoardRef::Task(task) = target {
        let evidence = PostEvidence {
            progress,
            verdict,
            trusted_head,
        };
        write_task_post_evidence(tx, ctx, entry, *task, &evidence)?;
    }
    insert_event(
        tx,
        ctx,
        Some(plan),
        kind,
        &entry.to_string(),
        to.as_ref(),
        body.as_str(),
    )?;
    Ok(ctx.change_reply(
        entry,
        Some(plan),
        None,
        if let BoardRef::Task(task) = target {
            Some(*task)
        } else {
            None
        },
    ))
}

struct PostEvidence<'a> {
    progress: Option<&'a ProgressInput>,
    verdict: Option<&'a ReviewVerdict>,
    trusted_head: Option<&'a tp_kernel::identity::GitOid>,
}

fn validate_post_target(
    tx: &Transaction<'_>,
    target: &BoardRef,
    supersedes: Option<EntryId>,
    has_structured_evidence: bool,
) -> Result<PlanId, BoardError> {
    let plan = target.plan_id().ok_or_else(|| {
        invalid(
            BoardErrorCode::InvalidReference,
            "post requires a plan or task",
        )
    })?;
    require_plan(tx, plan)?;
    if has_structured_evidence && !matches!(target, BoardRef::Task(_)) {
        return Err(invalid(
            BoardErrorCode::InvalidOptions,
            "structured progress and verdict require a task",
        ));
    }
    if let BoardRef::Task(task) = target {
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE plan_id=?1 AND ordinal=?2)",
                params![sql_number(plan.get()), sql_number(task.ordinal.get())],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        if !exists {
            return Err(invalid(
                BoardErrorCode::InvalidReference,
                format!("unknown task {task}"),
            ));
        }
    }
    if let Some(previous) = supersedes {
        let prior = read_entry(tx, previous)?;
        if prior.plan != Some(plan) {
            return Err(invalid(
                BoardErrorCode::InvalidReference,
                "superseded entry belongs to a different plan",
            ));
        }
    }
    Ok(plan)
}

fn write_task_post_evidence(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    entry: EntryId,
    task: TaskId,
    evidence: &PostEvidence<'_>,
) -> Result<(), BoardError> {
    tx.execute(
        "INSERT OR IGNORE INTO entry_refs(entry_id,target) VALUES(?1,?2)",
        params![sql_number(entry.get()), task.to_string()],
    )
    .map_err(sql_error)?;
    task_claims::attach_worker_post(tx, ctx, task, entry)?;
    let binding = board_queries::worker_reads::active_worker_binding(tx, ctx.actor_id, task)?;
    if let Some(progress) = evidence.progress {
        super::progress_evidence::write_progress(
            tx,
            ctx,
            entry,
            task,
            binding.as_ref().map(|value| &value.address),
            progress,
            evidence.trusted_head,
        )?;
    }
    if let Some(verdict) = evidence.verdict {
        super::progress_evidence::write_verdict(tx, ctx, entry, task, *verdict)?;
    }
    Ok(())
}

/// Truncates a commit summary to the entry text limit on a char boundary.
fn bounded_summary(text: &str) -> String {
    let mut end = text
        .len()
        .min(tp_board_domain::board_vocabulary::ENTRY_TEXT_LIMIT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[cfg(test)]
mod tests;
