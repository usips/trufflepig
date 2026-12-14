//! Role-specific task card transitions.

use super::super::task_claims::{StoredClaim, active_claim, claim_task, end_claim};
use super::task_move_authority::{
    ClaimHold, MoveRequest, check_initial_move_guards, resolve_release_authority,
    select_move_authority,
};
use super::{
    BoardError, BoardRecipient, BoardReply, OptionalExtension, TaskCard, TaskId, Transaction,
    WriteContext, insert_event, invalid, is_bound_worker, normalized_task_recipient, params,
    require_assignee, require_task, sql_error, sql_number, task_entry,
};
use tp_board_domain::board_protocol::{
    AuthoritySource, BoardErrorCode, ClaimEndReason, ClaimResume,
};
use tp_board_domain::board_vocabulary::{EntryKind, EntryText, TaskColumn};

struct MoveAuthorization {
    claim_doing: bool,
    holder: Option<StoredClaim>,
    authority: Option<AuthoritySource>,
}

pub(in crate::local_board) fn move_task(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    column: TaskColumn,
    to: Option<&BoardRecipient>,
) -> Result<BoardReply, BoardError> {
    let normalized_to = normalized_task_recipient(to, &ctx.actor)?;
    let to = normalized_to.as_ref();
    let card = require_task(tx, task)?;
    let authorized = authorize_task_move(tx, ctx, task, &card, column, to)?;
    if authorized.claim_doing {
        return claim_for_doing_move(tx, ctx, task, &card);
    }

    let holder = authorized.holder;
    let assign = to.is_some();
    let recipient = to.cloned().or_else(|| {
        holder
            .as_ref()
            .map(|claim| BoardRecipient::for_actor(&claim.record.actor))
    });
    if assign || column != TaskColumn::Doing {
        let _ = end_claim(
            tx,
            ctx,
            task,
            if assign {
                ClaimEndReason::Reassigned
            } else {
                ClaimEndReason::Released
            },
        )?;
    }
    tx.execute(
        "UPDATE tasks SET column_name=?3,assignee=coalesce(?4,assignee),seq=?5 WHERE plan_id=?1 AND ordinal=?2",
        params![
            sql_number(task.plan.get()),
            sql_number(task.ordinal.get()),
            column.as_str(),
            to.map(BoardRecipient::as_str),
            sql_number(ctx.seq.get())
        ],
    )
    .map_err(sql_error)?;
    let mut summary = format!("{task} -> {column}");
    if let Some(to) = to {
        summary.push_str(&format!(" (to {to})"));
    }
    if assign {
        summary.push_str("; assigned, awaiting recipient claim");
        if let Some(holder) = holder {
            summary.push_str(&format!("; reassigned from {}", holder.record.actor));
        }
    }
    let action_ctx = authorized
        .authority
        .map_or_else(|| ctx.clone(), |source| ctx.with_authority(source));
    let entry = task_entry(tx, &action_ctx, task, summary.clone(), recipient.as_ref())?;
    insert_event(
        tx,
        &action_ctx,
        Some(task.plan),
        EntryKind::Task,
        &task.to_string(),
        recipient.as_ref(),
        &summary,
    )?;
    Ok(action_ctx.change_reply(entry, Some(task.plan), None, Some(task)))
}

fn authorize_task_move(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    card: &TaskCard,
    column: TaskColumn,
    to: Option<&BoardRecipient>,
) -> Result<MoveAuthorization, BoardError> {
    let request = MoveRequest {
        task,
        card,
        column,
        to,
    };
    let holder = active_claim(tx, task, ctx.now, ctx.claim_ttl_secs)?;
    let hold = ClaimHold::of(holder.as_ref(), ctx.actor_id);
    let initial = check_initial_move_guards(tx, ctx, &request, hold)?;
    let owner_move = matches!(initial.decision_authority, Some(AuthoritySource::Owner));
    let (release_authority, delegated_release) =
        resolve_release_authority(tx, ctx, task, column, holder.as_ref(), hold)?;
    let has_release_authority = release_authority.is_some();
    let bound_worker = is_bound_worker(tx, task, ctx.actor_id)?;
    let task_authority = select_move_authority(
        &request,
        hold,
        &initial,
        release_authority,
        delegated_release,
    );
    if bound_worker
        && hold != ClaimHold::SelfActor
        && !initial.assigned_to_actor
        && task_authority.is_none()
    {
        return Err(invalid(
            BoardErrorCode::InvalidActor,
            "a bound worker needs separate claim, assignee, or grant authority to move the lead task",
        ));
    }
    if column == TaskColumn::Doing && to.is_none() && hold != ClaimHold::SelfActor {
        if hold == ClaimHold::OtherStale {
            return Err(invalid(
                BoardErrorCode::InvalidActor,
                format!("stale claim on {task} may only be released to todo or blocked"),
            ));
        }
        return Ok(MoveAuthorization {
            claim_doing: true,
            holder: None,
            authority: None,
        });
    }
    if hold == ClaimHold::None && !initial.assigned_to_actor && task_authority.is_none() {
        require_assignee(card, &ctx.actor, task)?;
        return Err(invalid(
            BoardErrorCode::InvalidActor,
            format!(
                "{task} requires its assignee or assign authority to move; use --to to assign a recipient"
            ),
        ));
    }
    if hold == ClaimHold::OtherFresh
        && !delegated_release
        && !has_release_authority
        && to.is_none()
        && !owner_move
    {
        return Err(invalid(
            BoardErrorCode::InvalidActor,
            format!("cannot move {task} held by another actor"),
        ));
    }
    Ok(MoveAuthorization {
        claim_doing: false,
        holder,
        authority: task_authority,
    })
}

fn claim_for_doing_move(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    card: &TaskCard,
) -> Result<BoardReply, BoardError> {
    let scope: Option<String> = tx
        .query_row(
            "SELECT scope FROM claims WHERE plan_id=?1 AND task_ordinal=?2 ORDER BY id DESC LIMIT 1",
            params![sql_number(task.plan.get()), sql_number(task.ordinal.get())],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    let scope = EntryText::new(scope.unwrap_or_else(|| card.title.as_str().to_owned()))
        .map_err(BoardError::from)?;
    claim_task(tx, ctx, task, Some(&scope), ClaimResume::No, None)
}
