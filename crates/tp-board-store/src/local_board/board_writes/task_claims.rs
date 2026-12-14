//! Exclusive task leases, ordinary activity, and durable claim history.

#[cfg(test)]
mod tests;

mod claim_activity;
mod claim_history;
mod claim_holders;
mod session_lifecycle;
mod worker_lifecycle;

use super::super::board_queries::worker_reads::{
    active_bound_worker_for_actor, active_worker_binding, worker_for_address,
};
pub(in crate::local_board) use claim_activity::{
    refresh_commit_claims, refresh_inbox_claims, refresh_plan_claims,
};
pub(in crate::local_board) use claim_history::{active_claim, read_claims_window, read_tasks};
use claim_holders::{claim_conflict, resolve_delegate};
pub(in crate::local_board) use session_lifecycle::{bye, settled_bye};
use tp_board_domain::board_protocol::BoardErrorCode;
pub(in crate::local_board) use worker_lifecycle::{
    add_worker, attach_worker_post, bind_worker, end_worker, end_workers_for_claim,
};

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::super::{
    BoardError, EntryDraft, WriteContext, actor_from_row, delegated_actor_from_row,
    ensure_actor_without_seen_bump, insert_entry, insert_event, invalid, require_plan, row_number,
    sql_error, sql_number,
};
use super::task_writes::{allocate_task, require_assignee, require_task};
#[cfg(test)]
use super::task_writes::{create_task, move_task};
use tp_board_domain::board_actor::{BoardActor, BoardRecipient, claim_vendor};
use tp_board_domain::board_ids::{EntryId, EventSeq, PlanId, TaskId};
use tp_board_domain::board_protocol::{
    BoardReply, ClaimDelegate, ClaimEndReason, ClaimRecord, ClaimResume, CommitCoauthor, TaskRecord,
};
use tp_board_domain::board_vocabulary::{EntryKind, EntryText, PlanTitle, TaskColumn};

/// Idle time required before a bare `--resume` may replace a live lease.
pub(in crate::local_board) const RESUME_IDLE_GRACE_SECS: i64 = 600;

pub(in crate::local_board) struct StoredClaim {
    pub(in crate::local_board) actor_id: i64,
    pub(in crate::local_board) record: ClaimRecord,
}

pub(in crate::local_board) fn carve_claim(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    plan: PlanId,
    title: &PlanTitle,
    scope: &EntryText,
    section: Option<&str>,
) -> Result<BoardReply, BoardError> {
    require_plan(tx, plan)?;
    let task = allocate_task(tx, ctx, plan, title, None, section)?;
    claim_task(tx, ctx, task, Some(scope), ClaimResume::No, None)
}

pub(in crate::local_board) fn claim_task(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    scope: Option<&EntryText>,
    resume: ClaimResume,
    delegate: Option<&ClaimDelegate>,
) -> Result<BoardReply, BoardError> {
    let card = require_task(tx, task)?;
    if card.column == TaskColumn::Done {
        return Err(invalid(
            BoardErrorCode::InvalidState,
            format!("{task} is done and cannot be claimed"),
        ));
    }
    check_bound_worker_claim_authority(tx, ctx, task)?;
    let delegation = match delegate {
        Some(target) => Some(resolve_delegate(tx, ctx, task, target)?),
        None => None,
    };
    let held;
    let delegator = ctx;
    let (ctx, delegated_by) = match &delegation {
        Some(resolved) => {
            held = resolved.holder_context(ctx);
            (&held, Some(resolved.delegated_by))
        }
        None => (ctx, None),
    };
    let holder = active_claim(tx, task, ctx.now, ctx.claim_ttl_secs)?;
    if holder.is_none() {
        require_assignee(&card, &ctx.actor, task)?;
    }
    if resume.is_resuming() {
        validate_resume_claim(tx, ctx, task, resume, holder.as_ref())?;
    }
    if delegation.is_none()
        && (resume.is_resuming() || scope.is_some())
        && let Some(holder) = holder
            .as_ref()
            .filter(|claim| claim.actor_id == ctx.actor_id)
    {
        return refresh_own_claim(tx, ctx, task, holder, scope);
    }
    let scope = scope
        .or_else(|| {
            holder
                .as_ref()
                .filter(|_| resume.is_resuming())
                .map(|claim| &claim.record.scope)
        })
        .ok_or_else(|| {
            invalid(
                BoardErrorCode::InvalidOptions,
                "claiming a task requires scope or resume",
            )
        })?;
    if let Some(holder) = &holder {
        release_existing_claim_for_takeover(tx, ctx, task, resume, holder)?;
    }
    let entry = insert_claim_and_update_task(tx, ctx, task, scope, delegated_by)?;
    let previous = holder
        .as_ref()
        .filter(|claim| claim.actor_id != ctx.actor_id);
    // A takeover notifies the previous holder, even when a delegation takes
    // over their stale lease. A fresh delegated claim notifies the delegate:
    // the event is authored by the delegator and addressed to the delegate,
    // so inbox filtering keeps it visible instead of hiding it as an own event.
    let recipient = previous
        .as_ref()
        .map(|claim| BoardRecipient::for_actor(&claim.record.actor))
        .or_else(|| {
            delegation
                .as_ref()
                .map(|resolved| BoardRecipient::for_actor(&resolved.actor))
        });
    let summary = claim_event_summary(
        task,
        scope,
        previous,
        resume,
        delegation.as_ref().map(|_| &delegator.actor),
    );
    let event_ctx = match &delegation {
        Some(_) => delegator,
        None => ctx,
    };
    insert_event(
        tx,
        event_ctx,
        Some(task.plan),
        EntryKind::Claim,
        &entry.to_string(),
        recipient.as_ref(),
        &summary,
    )?;
    Ok(ctx.change_reply(entry, Some(task.plan), None, Some(task)))
}

fn check_bound_worker_claim_authority(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
) -> Result<(), BoardError> {
    if !super::task_writes::is_bound_worker(tx, task, ctx.actor_id)? {
        return Ok(());
    }
    let holder = active_claim(tx, task, ctx.now, ctx.claim_ttl_secs)?;
    let already_lead = holder
        .as_ref()
        .is_some_and(|claim| claim.actor_id == ctx.actor_id);
    if already_lead {
        return Ok(());
    }
    let assignee: Option<String> = tx
        .query_row(
            "SELECT assignee FROM tasks WHERE plan_id=?1 AND ordinal=?2",
            params![sql_number(task.plan.get()), sql_number(task.ordinal.get())],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let assigned_to_actor = assignee
        .as_deref()
        .map(BoardRecipient::parse)
        .transpose()
        .map_err(BoardError::from)?
        .is_some_and(|recipient| recipient.matches(&ctx.actor));
    let assign_authority = super::super::board_authority::authority_for(
        tx,
        &ctx.actor,
        Some(task.plan),
        tp_board_domain::board_protocol::AuthorityRole::Assign,
        ctx.now,
    )?;
    if !assigned_to_actor && assign_authority.is_none() {
        return Err(invalid(
            BoardErrorCode::InvalidActor,
            "a bound worker needs separate claim, assignee, or assign authority to claim the lead task",
        ));
    }
    Ok(())
}

fn validate_resume_claim(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    resume: ClaimResume,
    holder: Option<&StoredClaim>,
) -> Result<(), BoardError> {
    let Some(previous) = holder else {
        let previous: Option<(u64, Option<String>)> = tx
            .query_row(
                concat!(
                    "SELECT entry_id,end_reason FROM claims ",
                    "WHERE plan_id=?1 AND task_ordinal=?2 AND ended_at IS NOT NULL ",
                    "ORDER BY id DESC LIMIT 1"
                ),
                params![sql_number(task.plan.get()), sql_number(task.ordinal.get())],
                |row| Ok((row_number(row, 0)?, row.get(1)?)),
            )
            .optional()
            .map_err(sql_error)?;
        let message = match previous {
            Some((entry, Some(reason))) if reason == ClaimEndReason::SessionEnded.as_str() => {
                format!(
                    "{task} has no live claim to resume: previous claim E{entry} ended when its session ended. Start a fresh claim with a scope: board claim {task} \"describe the work\""
                )
            }
            Some((entry, Some(reason))) => format!(
                "{task} has no live claim to resume: previous claim E{entry} ended (reason={reason}). Start a fresh claim with a scope: board claim {task} \"describe the work\""
            ),
            Some((entry, None)) => format!(
                "{task} has no live claim to resume: previous claim E{entry} ended. Start a fresh claim with a scope: board claim {task} \"describe the work\""
            ),
            None => format!(
                "{task} has no claim to resume. Start a fresh claim with a scope: board claim {task} \"describe the work\""
            ),
        };
        return Err(invalid(BoardErrorCode::InvalidState, message));
    };
    if let ClaimResume::Entry(entry) = resume
        && previous.record.entry != entry
    {
        return Err(invalid(
            BoardErrorCode::InvalidReference,
            format!("{entry} is not the current claim for {task}"),
        ));
    }
    if previous.record.actor.user != ctx.actor.user
        || previous.record.actor.host != ctx.actor.host
        || previous.record.actor.harness != ctx.actor.harness
    {
        return Err(invalid(
            BoardErrorCode::InvalidActor,
            "resume requires the same user, host, and harness",
        ));
    }
    Ok(())
}

fn refresh_own_claim(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    holder: &StoredClaim,
    scope: Option<&EntryText>,
) -> Result<BoardReply, BoardError> {
    // The caller already holds the lease: refresh it in place, keeping
    // the claim row, entry, claimed_at, and bound workers. No event is
    // written, so the receipt points at the claim entry's own seq.
    let entry = holder.record.entry;
    if let Some(text) = scope {
        tx.execute(
            "UPDATE claims SET scope=?4,last_active=?5 WHERE plan_id=?1 AND task_ordinal=?2 AND entry_id=?3 AND ended_at IS NULL",
            params![
                sql_number(task.plan.get()),
                sql_number(task.ordinal.get()),
                sql_number(entry.get()),
                text.as_str(),
                ctx.now
            ],
        )
        .map_err(sql_error)?;
    } else {
        tx.execute(
            "UPDATE claims SET last_active=?4 WHERE plan_id=?1 AND task_ordinal=?2 AND entry_id=?3 AND ended_at IS NULL",
            params![
                sql_number(task.plan.get()),
                sql_number(task.ordinal.get()),
                sql_number(entry.get()),
                ctx.now
            ],
        )
        .map_err(sql_error)?;
    }
    let seq = EventSeq::new(
        tx.query_row(
            "SELECT seq FROM entries WHERE id=?1",
            [sql_number(entry.get())],
            |row| row_number(row, 0),
        )
        .map_err(sql_error)?,
    );
    Ok(ctx.change_reply_at(seq, entry, Some(task.plan), Some(task)))
}

fn release_existing_claim_for_takeover(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    resume: ClaimResume,
    holder: &StoredClaim,
) -> Result<(), BoardError> {
    match resume {
        ClaimResume::No if holder.actor_id != ctx.actor_id && !holder.record.stale => {
            return Err(claim_conflict(task, &holder.record, ctx.now));
        }
        ClaimResume::Idle
            if holder.actor_id != ctx.actor_id
                && holder.record.last_active >= ctx.now.saturating_sub(RESUME_IDLE_GRACE_SECS) =>
        {
            return Err(claim_conflict(task, &holder.record, ctx.now));
        }
        _ => {}
    }
    let reason = if resume.is_resuming() {
        ClaimEndReason::Resumed
    } else if holder.actor_id == ctx.actor_id {
        ClaimEndReason::Released
    } else {
        ClaimEndReason::TakenOver
    };
    let _ = end_claim(tx, ctx, task, reason)?;
    Ok(())
}

fn insert_claim_and_update_task(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    scope: &EntryText,
    delegated_by: Option<i64>,
) -> Result<EntryId, BoardError> {
    let entry = insert_entry(
        tx,
        ctx,
        &EntryDraft {
            plan_id: Some(task.plan),
            kind: EntryKind::Claim,
            body: scope.as_str().to_owned(),
            to_whom: None,
            supersedes: None,
            repo_key: None,
            state: None,
        },
    )?;
    tx.execute(
        concat!(
            "INSERT INTO claims(plan_id,task_ordinal,actor_id,entry_id,scope,claimed_at,last_active,delegated_by) ",
            "VALUES(?1,?2,?3,?4,?5,?6,?6,?7)"
        ),
        params![
            sql_number(task.plan.get()),
            sql_number(task.ordinal.get()),
            ctx.actor_id,
            sql_number(entry.get()),
            scope.as_str(),
            ctx.now,
            delegated_by
        ],
    )
    .map_err(sql_error)?;
    if delegated_by.is_some() {
        // A delegated lease makes its holder live again, so the holder's later bye releases it.
        tx.execute(
            "UPDATE agent_sessions SET ended_at=NULL WHERE actor_id=?1",
            [ctx.actor_id],
        )
        .map_err(sql_error)?;
    }
    let assignee = BoardRecipient::for_actor(&ctx.actor);
    tx.execute(
        "UPDATE tasks SET column_name='doing',assignee=?3,seq=?4 WHERE plan_id=?1 AND ordinal=?2",
        params![
            sql_number(task.plan.get()),
            sql_number(task.ordinal.get()),
            assignee.as_str(),
            sql_number(ctx.seq.get())
        ],
    )
    .map_err(sql_error)?;
    Ok(entry)
}

fn claim_event_summary(
    task: TaskId,
    scope: &EntryText,
    previous: Option<&StoredClaim>,
    resume: ClaimResume,
    delegator: Option<&BoardActor>,
) -> String {
    let preview_end = scope
        .as_str()
        .char_indices()
        .map(|(offset, _)| offset)
        .take_while(|offset| *offset <= 2048)
        .last()
        .unwrap_or(0);
    let preview = if scope.as_str().len() > 2048 {
        &scope.as_str()[..preview_end]
    } else {
        scope.as_str()
    };
    let summary = match previous {
        Some(claim) if resume.is_resuming() => format!(
            "took {task}: {preview}; resumed claim from {}",
            claim.record.actor
        ),
        Some(claim) => format!(
            "took {task}: {preview}; took over stale claim from {}",
            claim.record.actor
        ),
        None => format!("took {task}: {preview}"),
    };
    match delegator {
        Some(actor) => format!("{summary} (via {})", actor.identity()),
        None => summary,
    }
}

pub(in crate::local_board) fn end_claim(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    reason: ClaimEndReason,
) -> Result<Option<EntryId>, BoardError> {
    let claim_start = tx
        .query_row(
            "SELECT entry_id FROM claims WHERE plan_id=?1 AND task_ordinal=?2 AND ended_at IS NULL ORDER BY id DESC LIMIT 1",
            params![sql_number(task.plan.get()), sql_number(task.ordinal.get())],
            |row| row_number(row, 0),
        )
        .optional()
        .map_err(sql_error)?
        .map(EntryId::new)
        .transpose()
        .map_err(BoardError::from)?;
    end_workers_for_claim(tx, ctx, task)?;
    let ended = tx.execute(
        "UPDATE claims SET ended_at=?3,end_reason=?4 WHERE plan_id=?1 AND task_ordinal=?2 AND ended_at IS NULL",
        params![sql_number(task.plan.get()), sql_number(task.ordinal.get()), ctx.now, reason.as_str()],
    ).map_err(sql_error)?;
    if ended == 0 {
        return Ok(None);
    }
    claim_start.map(Some).ok_or_else(|| {
        invalid(
            BoardErrorCode::BoardUnavailable,
            "ended claim has no start entry",
        )
    })
}
