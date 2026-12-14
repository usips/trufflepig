//! Worker-binding and transition authority checks for task card writes.

use super::super::super::board_authority::authority_for;
use super::super::task_claims::StoredClaim;
use super::{
    BoardError, BoardRecipient, OptionalExtension, TaskCard, WriteContext, invalid, sql_error,
    sql_number,
};
use rusqlite::{Transaction, params};
use tp_board_domain::board_ids::TaskId;
use tp_board_domain::board_protocol::{AuthorityRole, AuthoritySource, BoardErrorCode};
use tp_board_domain::board_vocabulary::TaskColumn;

pub(super) struct MoveRequest<'a> {
    pub(super) task: TaskId,
    pub(super) card: &'a TaskCard,
    pub(super) column: TaskColumn,
    pub(super) to: Option<&'a BoardRecipient>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum ClaimHold {
    None,
    SelfActor,
    OtherFresh,
    OtherStale,
}

impl ClaimHold {
    pub(super) fn of(holder: Option<&StoredClaim>, actor_id: i64) -> Self {
        match holder {
            None => Self::None,
            Some(claim) if claim.actor_id == actor_id => Self::SelfActor,
            Some(claim) if claim.record.stale => Self::OtherStale,
            Some(_) => Self::OtherFresh,
        }
    }

    pub(super) fn is_other(self) -> bool {
        matches!(self, Self::OtherFresh | Self::OtherStale)
    }
}

pub(super) struct InitialMoveCheck {
    pub(super) decision_authority: Option<AuthoritySource>,
    pub(super) assign_authority: Option<AuthoritySource>,
    pub(super) creator_plain_move: bool,
    pub(super) assigned_to_actor: bool,
}

pub(in crate::local_board) fn is_bound_worker(
    tx: &Transaction<'_>,
    task: TaskId,
    actor_id: i64,
) -> Result<bool, BoardError> {
    tx.query_row(
        concat!(
            "SELECT EXISTS(SELECT 1 FROM claim_workers w JOIN claims c ON c.id=w.claim_id ",
            "WHERE w.plan_id=?1 AND w.task_ordinal=?2 AND w.actor_id=?3 ",
            "AND w.ended_at IS NULL AND c.ended_at IS NULL)"
        ),
        params![
            sql_number(task.plan.get()),
            sql_number(task.ordinal.get()),
            actor_id
        ],
        |row| row.get(0),
    )
    .map_err(sql_error)
}

pub(super) fn resolve_release_authority(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    column: TaskColumn,
    holder: Option<&StoredClaim>,
    hold: ClaimHold,
) -> Result<(Option<AuthoritySource>, bool), BoardError> {
    let release_column = matches!(column, TaskColumn::Todo | TaskColumn::Blocked);
    let released_by_delegator = holder.is_some_and(|claim| {
        claim
            .record
            .delegated_by
            .as_ref()
            .is_some_and(|delegator| *delegator == ctx.actor)
    });
    let release_authority =
        if hold == ClaimHold::OtherFresh && release_column && !released_by_delegator {
            authority_for(
                tx,
                &ctx.actor,
                Some(task.plan),
                AuthorityRole::Release,
                ctx.now,
            )?
        } else {
            None
        };
    Ok((
        release_authority,
        hold.is_other() && release_column && released_by_delegator,
    ))
}

pub(super) fn select_move_authority(
    request: &MoveRequest<'_>,
    hold: ClaimHold,
    initial: &InitialMoveCheck,
    release_authority: Option<AuthoritySource>,
    delegated_release: bool,
) -> Option<AuthoritySource> {
    let owner_move = matches!(initial.decision_authority, Some(AuthoritySource::Owner));
    let reopening_done =
        request.card.column == TaskColumn::Done && request.column == TaskColumn::Todo;
    if owner_move {
        Some(AuthoritySource::Owner)
    } else if request.to.is_some() {
        initial.assign_authority.clone()
    } else if reopening_done {
        initial.decision_authority.clone()
    } else if delegated_release {
        Some(AuthoritySource::Delegator)
    } else if hold == ClaimHold::OtherStale {
        Some(AuthoritySource::Stale)
    } else if release_authority.is_some() {
        release_authority
    } else if hold == ClaimHold::SelfActor {
        Some(AuthoritySource::Holder)
    } else if initial.creator_plain_move {
        Some(AuthoritySource::Creator)
    } else {
        initial.assign_authority.clone()
    }
}

pub(super) fn check_initial_move_guards(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    request: &MoveRequest<'_>,
    hold: ClaimHold,
) -> Result<InitialMoveCheck, BoardError> {
    let (task, card, column, to) = (request.task, request.card, request.column, request.to);
    let release_column = matches!(column, TaskColumn::Todo | TaskColumn::Blocked);
    let creator_plain_move = to.is_none()
        && hold == ClaimHold::None
        && card.assignee.is_none()
        && matches!(card.column, TaskColumn::Todo | TaskColumn::Blocked)
        && release_column
        && card.column != column
        && task_created_by(tx, task, ctx.actor_id)?;
    let decision_authority = authority_for(
        tx,
        &ctx.actor,
        Some(task.plan),
        AuthorityRole::Decide,
        ctx.now,
    )?;
    let owner_move = matches!(decision_authority, Some(AuthoritySource::Owner));
    if hold == ClaimHold::OtherStale && !release_column && !owner_move {
        return Err(invalid(
            BoardErrorCode::InvalidActor,
            format!("stale claim on {task} may only be released to todo or blocked"),
        ));
    }
    if card.column == TaskColumn::Done
        && column != TaskColumn::Done
        && (column != TaskColumn::Todo || decision_authority.is_none())
    {
        return Err(invalid(
            BoardErrorCode::InvalidState,
            format!("{task} is done and can only be reopened to todo with decide authority"),
        ));
    }
    let assigned_to_actor = card
        .assignee
        .as_ref()
        .is_some_and(|assignee| assignee.matches(&ctx.actor));
    let cancel_pending_assignment = to.is_none()
        && column == TaskColumn::Todo
        && card.column == TaskColumn::Doing
        && hold == ClaimHold::None
        && card.assignee.is_some()
        && !assigned_to_actor;
    let assign_for_plain_release = to.is_none()
        && hold == ClaimHold::None
        && !assigned_to_actor
        && release_column
        && !creator_plain_move;
    let assign_authority = if to.is_some() || cancel_pending_assignment || assign_for_plain_release
    {
        authority_for(
            tx,
            &ctx.actor,
            Some(task.plan),
            AuthorityRole::Assign,
            ctx.now,
        )?
    } else {
        None
    };
    if (to.is_some() || cancel_pending_assignment) && assign_authority.is_none() {
        return Err(invalid(
            BoardErrorCode::InvalidActor,
            if to.is_some() {
                "task assignment requires assign authority"
            } else {
                "cancelling another actor's pending assignment requires assign authority"
            },
        ));
    }
    if matches!(column, TaskColumn::Done | TaskColumn::Review)
        && hold != ClaimHold::SelfActor
        && !owner_move
    {
        return Err(invalid(
            BoardErrorCode::InvalidActor,
            format!(
                "only the active claim holder or plan's human owner may move {task} to {column}"
            ),
        ));
    }
    Ok(InitialMoveCheck {
        decision_authority,
        assign_authority,
        creator_plain_move,
        assigned_to_actor,
    })
}

/// Task rows do not store their creator, so read it from the immutable create event.
fn task_created_by(tx: &Transaction<'_>, task: TaskId, actor_id: i64) -> Result<bool, BoardError> {
    let created_by: Option<i64> = tx
        .query_row(
            concat!(
                "SELECT e.actor_id FROM entries e JOIN entry_refs r ON r.entry_id=e.id ",
                "WHERE r.target=?1 AND e.kind='task' AND e.body LIKE ?2 ",
                "ORDER BY e.seq ASC LIMIT 1"
            ),
            params![task.to_string(), format!("created {task}:%")],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    Ok(created_by == Some(actor_id))
}
