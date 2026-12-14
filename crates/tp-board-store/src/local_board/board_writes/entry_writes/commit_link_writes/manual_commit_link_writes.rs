//! Manual commit links with linker attribution and durable replay receipts.

use super::super::commit_link_authority::{
    PlanCommitEntry, TaskLinkReceipt, plan_commit_entry, record_plan_link, require_link_authority,
    task_link_receipt,
};
use super::{
    BoardChange, BoardError, BoardErrorCode, BoardReply, BoardResult, EntryId, EntryKind,
    LinkedCommit, TaskId, Transaction, WriteContext, insert_commit_row, insert_event, invalid,
    params, sql_error, sql_number, task_claims,
};

/// Manual links name the linker and record `manual` provenance. Relinking the
/// same task replays the original receipt; linking another task of the plan
/// writes a new event without duplicating the plan link.
pub(in crate::local_board) fn link_commit(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    task: TaskId,
    commit: &LinkedCommit,
) -> Result<BoardReply, BoardError> {
    let plan = task.plan;
    let link_ctx = ctx.with_authority(require_link_authority(tx, &ctx.actor, plan, ctx.now)?);
    let task_exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE plan_id=?1 AND ordinal=?2)",
            params![sql_number(plan.get()), sql_number(task.ordinal.get())],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if !task_exists {
        return Err(invalid(
            BoardErrorCode::InvalidReference,
            format!("unknown task {task}"),
        ));
    }
    insert_commit_row(tx, commit)?;
    let existing_entry = plan_commit_entry(tx, commit, plan)?;
    if let Some(receipt) = task_link_receipt(tx, &commit.repo_key, &commit.oid, task)? {
        return replay_existing_link(task, existing_entry, &receipt);
    }
    let plan_entry = match existing_entry {
        Some(entry) => entry,
        None => record_plan_link(tx, &link_ctx, commit, plan)?,
    };
    persist_manual_task_link(tx, &link_ctx, task, commit, plan_entry.entry)?;
    Ok(BoardReply::new(
        "local",
        BoardResult::Change(Box::new(BoardChange {
            transferred_to: None,
            entry: plan_entry.entry,
            seq: link_ctx.seq,
            plan: Some(plan),
            revision: None,
            task: Some(task),
            deduplicated: false,
        })),
    ))
}

fn replay_existing_link(
    task: TaskId,
    existing_entry: Option<PlanCommitEntry>,
    receipt: &TaskLinkReceipt,
) -> Result<BoardReply, BoardError> {
    let plan_entry = existing_entry.ok_or_else(|| {
        invalid(
            BoardErrorCode::InvalidState,
            format!("commit link for {task} has no plan-level entry"),
        )
    })?;
    let (seq, deduplicated) = match receipt {
        TaskLinkReceipt::Manual(seq) => (*seq, true),
        TaskLinkReceipt::ManualWithoutEvent => {
            return Err(invalid(
                BoardErrorCode::InvalidState,
                format!("manual commit link for {task} has no stored event receipt"),
            ));
        }
        TaskLinkReceipt::Scan => (plan_entry.seq, true),
    };
    Ok(BoardReply::new(
        "local",
        BoardResult::Change(Box::new(BoardChange {
            transferred_to: None,
            entry: plan_entry.entry,
            seq,
            plan: Some(task.plan),
            revision: None,
            task: Some(task),
            deduplicated,
        })),
    ))
}

fn persist_manual_task_link(
    tx: &Transaction<'_>,
    link_ctx: &WriteContext,
    task: TaskId,
    commit: &LinkedCommit,
    plan_entry: EntryId,
) -> Result<(), BoardError> {
    let plan = task.plan;
    let oid_hex = commit.oid.to_hex();
    tx.execute(
        "INSERT OR IGNORE INTO plan_repos(plan_id,repo_key) VALUES(?1,?2)",
        params![sql_number(plan.get()), commit.repo_key.as_str()],
    )
    .map_err(sql_error)?;
    let inserted = tx
        .execute(
            "INSERT OR IGNORE INTO commit_tasks(repo_key,oid,plan_id,task_ordinal,source) VALUES(?1,?2,?3,?4,'manual')",
            params![
                commit.repo_key.as_str(),
                oid_hex.as_str(),
                sql_number(plan.get()),
                sql_number(task.ordinal.get())
            ],
        )
        .map_err(sql_error)?;
    if inserted == 0 {
        return Err(invalid(
            BoardErrorCode::InvalidState,
            format!("commit link for {task} changed during its write"),
        ));
    }
    task_claims::refresh_commit_claims(
        tx,
        plan,
        task.ordinal,
        &commit.coauthors,
        commit.committed_at,
        link_ctx.now,
    )?;
    insert_event(
        tx,
        link_ctx,
        Some(plan),
        EntryKind::Commit,
        &plan_entry.to_string(),
        None,
        &format!("linked {oid_hex} to {task} by hand"),
    )?;
    let linked = tx
        .execute(
            concat!(
                "UPDATE commit_tasks SET link_seq=?5 WHERE repo_key=?1 AND oid=?2 ",
                "AND plan_id=?3 AND task_ordinal=?4 AND source='manual' AND link_seq IS NULL"
            ),
            params![
                commit.repo_key.as_str(),
                oid_hex.as_str(),
                sql_number(plan.get()),
                sql_number(task.ordinal.get()),
                sql_number(link_ctx.seq.get())
            ],
        )
        .map_err(sql_error)?;
    if linked != 1 {
        return Err(invalid(
            BoardErrorCode::InvalidState,
            format!("manual commit link for {task} could not store its event receipt"),
        ));
    }
    Ok(())
}
