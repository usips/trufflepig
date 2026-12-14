//! Task ordinal ceilings and claim source sequences bound current-state collection pages.

mod claim_windows;
mod overview_task_windows;
mod recent_task_windows;
#[cfg(test)]
mod tests;

use rusqlite::{Connection, Row, params};
use tp_board_domain::board_protocol::BoardErrorCode;

#[cfg(test)]
use super::super::WriteContext;
use super::super::{BoardError, invalid, require_plan, row_number, sql_error, sql_number};
use super::board_reads::task_lineage;
use super::collection_reads::{ACTIVE_TASKS, count, sequence_window, validate_limit};
pub(in crate::local_board) use claim_windows::{claim_window, claims_page};
pub(in crate::local_board) use overview_task_windows::overview_task_window;
use recent_task_windows::recent_task_window;
use tp_board_domain::board_actor::BoardRecipient;
#[cfg(test)]
use tp_board_domain::board_collections::ClaimCursor;
use tp_board_domain::board_collections::{TaskCeiling, TaskPage};
#[cfg(test)]
use tp_board_domain::board_ids::{EntryId, RepoKey};
use tp_board_domain::board_ids::{EventSeq, PlanId, TaskId};
use tp_board_domain::board_protocol::{
    BoardOp, BoardReply, BoardResult, DoneTasksPage, DoneTasksPeriod, ReadScope, TaskCursor,
    TaskOrder, TaskRecord,
};
use tp_board_domain::board_vocabulary::{PlanTitle, TaskColumn};

const NESTED_PAGE_LIMIT: usize = 200;
pub(in crate::local_board) const TASK_SELECT: &str = concat!(
    "SELECT t.ordinal,t.title,CASE WHEN outgoing.source_plan IS NULL THEN t.column_name ELSE 'transferred' END,",
    "t.assignee,t.section,t.seq,completion.created_at,t.plan_id,",
    "incoming.source_plan,incoming.source_ordinal,outgoing.destination_plan,outgoing.destination_ordinal ",
    "FROM tasks t LEFT JOIN events completion ON completion.seq=t.seq AND t.column_name='done' ",
    "LEFT JOIN task_transfers incoming ON incoming.destination_plan=t.plan_id AND incoming.destination_ordinal=t.ordinal ",
    "LEFT JOIN task_transfers outgoing ON outgoing.source_plan=t.plan_id AND outgoing.source_ordinal=t.ordinal"
);

const TASK_COLUMN_FILTER: &str = concat!(
    "(?4 IS NULL OR (?4='transferred' AND EXISTS(SELECT 1 FROM task_transfers transferred ",
    "WHERE transferred.source_plan=t.plan_id AND transferred.source_ordinal=t.ordinal)) ",
    "OR (?4<>'transferred' AND t.column_name=?4 AND NOT EXISTS(SELECT 1 FROM task_transfers transferred ",
    "WHERE transferred.source_plan=t.plan_id AND transferred.source_ordinal=t.ordinal)))"
);

pub(in crate::local_board) fn task_row(
    row: &Row<'_>,
    plan: PlanId,
) -> Result<TaskRecord, BoardError> {
    let assignee: Option<String> = row.get(3).map_err(sql_error)?;
    let predecessor = task_lineage::task_id_from_pair(
        row.get(8).map_err(sql_error)?,
        row.get(9).map_err(sql_error)?,
    )?;
    let successor = task_lineage::task_id_from_pair(
        row.get(10).map_err(sql_error)?,
        row.get(11).map_err(sql_error)?,
    )?;
    Ok(TaskRecord {
        id: TaskId::new(plan, row_number(row, 0).map_err(sql_error)?).map_err(BoardError::from)?,
        title: PlanTitle::new(row.get::<_, String>(1).map_err(sql_error)?)
            .map_err(BoardError::from)?,
        column: row
            .get::<_, String>(2)
            .map_err(sql_error)?
            .parse()
            .map_err(BoardError::from)?,
        assignee: assignee
            .as_deref()
            .map(BoardRecipient::parse)
            .transpose()
            .map_err(BoardError::from)?,
        section: row.get(4).map_err(sql_error)?,
        seq: EventSeq::new(row_number(row, 5).map_err(sql_error)?),
        done_at: row.get(6).map_err(sql_error)?,
        transferred_from: predecessor,
        transferred_to: successor,
    })
}

#[derive(Clone, Copy, Default)]
pub(in crate::local_board) struct TaskSelection {
    pub column: Option<TaskColumn>,
    pub order: TaskOrder,
    pub before: Option<TaskCursor>,
}

pub(in crate::local_board) fn tasks_page(
    conn: &Connection,
    plan: PlanId,
    after: Option<TaskId>,
    ceiling: Option<TaskCeiling>,
    through: Option<EventSeq>,
    limit: usize,
    selection: &TaskSelection,
) -> Result<BoardReply, BoardError> {
    BoardOp::Tasks {
        plan,
        column: selection.column,
        order: selection.order,
        before: selection.before,
        after,
        ceiling,
        through,
        limit,
    }
    .validate()
    .map_err(BoardError::from)?;
    let page = if selection.order == TaskOrder::RecentFirst {
        require_plan(conn, plan)?;
        let (_, through) = sequence_window(conn, None, through)?;
        let recent = recent_task_window(
            conn,
            &ReadScope::All,
            Some(plan),
            selection.column,
            None,
            selection.before,
            limit,
        )?;
        TaskPage {
            plan,
            column: selection.column,
            order: selection.order,
            tasks: recent.tasks,
            before: selection.before,
            next_before: recent.next_before,
            omitted: recent.omitted,
            after: None,
            next_after: None,
            ceiling: task_ceiling(conn, plan)?,
            through,
        }
    } else {
        task_window(conn, plan, after, ceiling, through, limit, selection.column)?
    };
    Ok(BoardReply::new("local", BoardResult::Tasks(Box::new(page))))
}

pub(in crate::local_board) fn done_tasks_page(
    conn: &Connection,
    scope: &ReadScope,
    plan: Option<PlanId>,
    period: Option<&DoneTasksPeriod>,
    before: Option<TaskCursor>,
    limit: usize,
    server_now: i64,
) -> Result<BoardReply, BoardError> {
    if let Some(plan) = plan {
        require_plan(conn, plan)?;
    }
    let recent = recent_task_window(
        conn,
        scope,
        plan,
        Some(TaskColumn::Done),
        period,
        before,
        limit,
    )?;
    Ok(BoardReply::new(
        "local",
        BoardResult::DoneTasks(Box::new(DoneTasksPage {
            scope: scope.clone(),
            tasks: recent.tasks,
            before,
            next_before: recent.next_before,
            omitted: recent.omitted,
            server_now,
        })),
    ))
}

fn task_ceiling(conn: &Connection, plan: PlanId) -> Result<TaskCeiling, BoardError> {
    let ordinal = conn
        .query_row(
            "SELECT coalesce(max(ordinal),0) FROM tasks WHERE plan_id=?1",
            [sql_number(plan.get())],
            |row| row_number(row, 0),
        )
        .map_err(sql_error)?;
    Ok(TaskCeiling { plan, ordinal })
}

pub(in crate::local_board) fn task_window(
    conn: &Connection,
    plan: PlanId,
    after: Option<TaskId>,
    ceiling: Option<TaskCeiling>,
    through: Option<EventSeq>,
    limit: usize,
    column: Option<TaskColumn>,
) -> Result<TaskPage, BoardError> {
    validate_limit(limit, NESTED_PAGE_LIMIT)?;
    if let Some(after) = after {
        after.validate().map_err(BoardError::from)?;
        if after.plan != plan {
            return Err(invalid(
                BoardErrorCode::InvalidReference,
                "task cursor belongs to a different plan",
            ));
        }
    }
    if let Some(ceiling) = ceiling {
        ceiling.validate().map_err(BoardError::from)?;
        if ceiling.plan != plan {
            return Err(invalid(
                BoardErrorCode::InvalidReference,
                "task ceiling belongs to a different plan",
            ));
        }
    }
    require_plan(conn, plan)?;
    let ceiling = match ceiling {
        Some(ceiling) => ceiling,
        None => task_ceiling(conn, plan)?,
    };
    let (_, through) = sequence_window(conn, None, through)?;
    let parameters = params![
        sql_number(plan.get()),
        sql_number(after.map_or(0, |task| task.ordinal.get())),
        sql_number(ceiling.ordinal),
        column.map(|column| column.to_string()),
    ];
    let total = count(
        conn,
        &format!(
            "SELECT count(*) FROM tasks t WHERE t.plan_id=?1 AND t.ordinal>?2 AND t.ordinal<=?3 AND {TASK_COLUMN_FILTER}"
        ),
        parameters,
    )?;
    let mut statement = conn
        .prepare(&format!(
            "{TASK_SELECT} WHERE t.plan_id=?1 AND t.ordinal>?2 AND t.ordinal<=?3 \
             AND {TASK_COLUMN_FILTER} ORDER BY t.ordinal LIMIT ?5"
        ))
        .map_err(sql_error)?;
    let mut rows = statement
        .query(params![
            sql_number(plan.get()),
            sql_number(after.map_or(0, |task| task.ordinal.get())),
            sql_number(ceiling.ordinal),
            column.map(|column| column.to_string()),
            sql_number((limit + 1) as u64)
        ])
        .map_err(sql_error)?;
    let mut tasks = Vec::with_capacity((limit + 1).min(total));
    while let Some(row) = rows.next().map_err(sql_error)? {
        tasks.push(task_row(row, plan)?);
    }
    let next_after = if tasks.len() > limit {
        tasks.truncate(limit);
        tasks.last().map(|task| task.id)
    } else {
        None
    };
    Ok(TaskPage {
        plan,
        column,
        order: TaskOrder::Ordinal,
        omitted: total.saturating_sub(tasks.len()),
        tasks,
        after,
        before: None,
        ceiling,
        through,
        next_after,
        next_before: None,
    })
}
