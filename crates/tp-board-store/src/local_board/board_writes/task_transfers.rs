//! Atomic cross-plan task succession with immutable history links.

#[cfg(test)]
mod tests;

use super::super::{
    BoardError, EntryDraft, WriteContext, insert_entry, insert_event, invalid, require_plan,
    sql_error, sql_number, sqlite_id,
};
use rusqlite::{OptionalExtension, Transaction, params};
use tp_board_domain::board_actor::BoardRecipient;
use tp_board_domain::board_ids::{EntryId, PlanId, TaskId};
use tp_board_domain::board_protocol::BoardErrorCode;
use tp_board_domain::board_protocol::{
    AuthorityRole, AuthoritySource, BoardChange, BoardReply, BoardResult,
};
use tp_board_domain::board_vocabulary::{EntryKind, EntryText, PlanTitle, TaskColumn};

pub(in crate::local_board) fn transfer_task(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    destination: PlanId,
    note: &EntryText,
) -> Result<BoardReply, BoardError> {
    if task.plan == destination {
        return Err(invalid(
            BoardErrorCode::InvalidReference,
            "task transfer requires a different destination plan",
        ));
    }
    require_plan(tx, task.plan)?;
    require_plan(tx, destination)?;
    super::plan_lifecycle::require_open(tx, task.plan)?;
    super::plan_lifecycle::require_open(tx, destination)?;
    require_current(tx, task)?;
    if super::super::board_queries::board_reads::task_lineage::has_live_claims_or_workers(tx, task)?
    {
        return Err(invalid(
            BoardErrorCode::InvalidState,
            format!("{task} has a live claim or worker and cannot be transferred"),
        ));
    }

    let source = load_transfer_source(tx, task)?;
    let authorities = TransferAuthorities {
        source_decide: require_authority(tx, ctx, task.plan, AuthorityRole::Decide)?,
        destination_decide: require_authority(tx, ctx, destination, AuthorityRole::Decide)?,
        destination_assign: if source.assignee.is_some() {
            Some(require_authority(
                tx,
                ctx,
                destination,
                AuthorityRole::Assign,
            )?)
        } else {
            None
        },
    };
    let authorized = ctx.with_authority(authorities.source_decide.clone());

    let destination_task = super::task_writes::allocate_task(
        tx,
        ctx,
        destination,
        &source.title,
        source.assignee.as_ref(),
        source.section.as_deref(),
    )?;
    tx.execute(
        "UPDATE tasks SET column_name=?3,seq=?4 WHERE plan_id=?1 AND ordinal=?2",
        params![
            sql_number(destination_task.plan.get()),
            sql_number(destination_task.ordinal.get()),
            source.column.as_str(),
            sql_number(ctx.seq.get())
        ],
    )
    .map_err(sql_error)?;

    let entry = insert_entry(
        tx,
        &authorized,
        &EntryDraft {
            plan_id: Some(task.plan),
            kind: EntryKind::TaskTransfer,
            body: note.as_str().to_owned(),
            to_whom: source.assignee.clone(),
            supersedes: None,
            repo_key: None,
            state: None,
        },
    )?;
    record_transfer_lineage(tx, ctx, task, destination_task, entry, &authorities)?;
    let summary = format!("transferred {task} to {destination_task}");
    insert_event(
        tx,
        &authorized,
        Some(task.plan),
        EntryKind::TaskTransfer,
        &task.to_string(),
        source.assignee.as_ref(),
        &summary,
    )?;
    Ok(change_reply(&authorized, entry, task, destination_task))
}

struct TransferSource {
    title: PlanTitle,
    column: TaskColumn,
    assignee: Option<BoardRecipient>,
    section: Option<String>,
}

struct TransferAuthorities {
    source_decide: AuthoritySource,
    destination_decide: AuthoritySource,
    destination_assign: Option<AuthoritySource>,
}

fn load_transfer_source(tx: &Transaction<'_>, task: TaskId) -> Result<TransferSource, BoardError> {
    let source: Option<(String, String, Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT title,column_name,assignee,section FROM tasks WHERE plan_id=?1 AND ordinal=?2",
            params![sql_number(task.plan.get()), sql_number(task.ordinal.get())],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(sql_error)?;
    let (title, column, assignee, section) = source.ok_or_else(|| {
        invalid(
            BoardErrorCode::InvalidReference,
            format!("unknown task {task}"),
        )
    })?;
    let title = PlanTitle::new(title).map_err(BoardError::from)?;
    let column: TaskColumn = column.parse().map_err(BoardError::from)?;
    if column == TaskColumn::Done {
        return Err(invalid(
            BoardErrorCode::InvalidState,
            format!("{task} is done and cannot be transferred"),
        ));
    }
    let assignee = assignee
        .as_deref()
        .map(BoardRecipient::parse)
        .transpose()
        .map_err(BoardError::from)?;
    Ok(TransferSource {
        title,
        column,
        assignee,
        section,
    })
}

fn record_transfer_lineage(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    destination_task: TaskId,
    entry: EntryId,
    authorities: &TransferAuthorities,
) -> Result<(), BoardError> {
    for reference in [task, destination_task] {
        tx.execute(
            "INSERT OR IGNORE INTO entry_refs(entry_id,target) VALUES(?1,?2)",
            params![sql_number(entry.get()), reference.to_string()],
        )
        .map_err(sql_error)?;
    }
    let (source_basis, source_entry) = audit_source(&authorities.source_decide)?;
    let (destination_basis, destination_entry) = audit_source(&authorities.destination_decide)?;
    let (assign_basis, assign_entry) = authorities
        .destination_assign
        .as_ref()
        .map(audit_source)
        .transpose()?
        .map_or((None, None), |(basis, entry)| (Some(basis), entry));
    tx.execute(
        concat!(
            "INSERT INTO task_transfers(source_plan,source_ordinal,destination_plan,destination_ordinal,",
            "entry_id,source_decide_basis,source_decide_entry,destination_decide_basis,",
            "destination_decide_entry,destination_assign_basis,destination_assign_entry) ",
            "VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)"
        ),
        params![
            sql_number(task.plan.get()),
            sql_number(task.ordinal.get()),
            sql_number(destination_task.plan.get()),
            sql_number(destination_task.ordinal.get()),
            sql_number(entry.get()),
            source_basis,
            source_entry,
            destination_basis,
            destination_entry,
            assign_basis,
            assign_entry
        ],
    )
    .map_err(sql_error)?;
    tx.execute(
        "UPDATE tasks SET seq=?3 WHERE plan_id=?1 AND ordinal=?2",
        params![
            sql_number(task.plan.get()),
            sql_number(task.ordinal.get()),
            sql_number(ctx.seq.get())
        ],
    )
    .map_err(sql_error)?;
    Ok(())
}

pub(in crate::local_board) fn require_current(
    conn: &rusqlite::Connection,
    task: TaskId,
) -> Result<(), BoardError> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE plan_id=?1 AND ordinal=?2)",
            params![sql_number(task.plan.get()), sql_number(task.ordinal.get())],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if !exists {
        return Err(invalid(
            BoardErrorCode::InvalidReference,
            format!("unknown task {task}"),
        ));
    }
    if let Some(successor) =
        super::super::board_queries::board_reads::task_lineage::links(conn, task)?.successor
    {
        return Err(invalid(
            BoardErrorCode::InvalidState,
            format!("{task} was transferred to {successor}; use the successor card"),
        ));
    }
    Ok(())
}

fn require_authority(
    conn: &rusqlite::Connection,
    ctx: &WriteContext,
    plan: PlanId,
    role: AuthorityRole,
) -> Result<AuthoritySource, BoardError> {
    crate::local_board::board_authority::authority_for(conn, &ctx.actor, Some(plan), role, ctx.now)?
        .ok_or_else(|| {
            invalid(
                BoardErrorCode::InvalidActor,
                format!("{} lacks {role} authority for {plan}", ctx.actor),
            )
        })
}

fn audit_source(source: &AuthoritySource) -> Result<(&'static str, Option<i64>), BoardError> {
    match source.basis() {
        "owner" => Ok(("owner", None)),
        "grant" => Ok((
            "grant",
            source
                .grant_entry()
                .map(|entry| sqlite_id(entry.get()))
                .transpose()?,
        )),
        _ => Err(invalid(
            BoardErrorCode::BoardUnavailable,
            "task transfer resolved an unsupported authority source",
        )),
    }
}

fn change_reply(
    ctx: &WriteContext,
    entry: EntryId,
    source: TaskId,
    destination: TaskId,
) -> BoardReply {
    BoardReply::new(
        "local",
        BoardResult::Change(Box::new(BoardChange {
            entry,
            seq: ctx.seq,
            plan: Some(source.plan),
            revision: None,
            task: Some(source),
            transferred_to: Some(destination),
            deduplicated: false,
        })),
    )
}
