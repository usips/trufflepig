//! Current-state task pages continue by completion sequence and numeric task identity.
use super::{NESTED_PAGE_LIMIT, TASK_SELECT, task_row};
use crate::local_board::board_queries::collection_reads::{count, validate_limit};
use crate::local_board::board_queries::read_scope_sql::ScopeSql;
use crate::local_board::{row_number, sql_error, sqlite_id};
use rusqlite::{Connection, params_from_iter, types::Value};
use tp_board_domain::board_ids::PlanId;
use tp_board_domain::board_protocol::{
    BoardError, DoneTasksPeriod, ReadScope, TaskCursor, TaskRecord,
};
use tp_board_domain::board_vocabulary::TaskColumn;

pub(super) struct RecentTaskWindow {
    pub tasks: Vec<TaskRecord>,
    pub next_before: Option<TaskCursor>,
    pub omitted: usize,
}

pub(super) fn recent_task_window(
    conn: &Connection,
    scope: &ReadScope,
    plan: Option<PlanId>,
    column: Option<TaskColumn>,
    period: Option<&DoneTasksPeriod>,
    before: Option<TaskCursor>,
    limit: usize,
) -> Result<RecentTaskWindow, BoardError> {
    validate_limit(limit, NESTED_PAGE_LIMIT)?;
    if let Some(before) = before {
        before.validate().map_err(BoardError::from)?;
    }
    if let Some(period) = period {
        period.validate().map_err(BoardError::from)?;
    }
    let scope = ScopeSql::new(scope)?;
    let predicate = ScopeSql::plan_predicate("t.plan_id", 1, 2);
    let column_filter = concat!(
        "(?4 IS NULL OR (?4='transferred' AND EXISTS(SELECT 1 FROM task_transfers transferred ",
        "WHERE transferred.source_plan=t.plan_id AND transferred.source_ordinal=t.ordinal)) ",
        "OR (?4<>'transferred' AND t.column_name=?4 AND NOT EXISTS(SELECT 1 FROM task_transfers transferred ",
        "WHERE transferred.source_plan=t.plan_id AND transferred.source_ordinal=t.ordinal)))"
    );
    let mut values: [Value; 10] = std::array::from_fn(|_| Value::Null);
    values[0] = Value::Integer(scope.kind);
    values[1] = Value::Text(scope.keys_json);
    values[2] = number(plan.map(PlanId::get))?;
    values[3] = column.map_or(Value::Null, |column| Value::Text(column.to_string()));
    values[4] = number(before.map(|cursor| cursor.seq.get()))?;
    values[5] = number(before.map(|cursor| cursor.id.plan.get()))?;
    values[6] = number(before.map(|cursor| cursor.id.ordinal.get()))?;
    let (completion_filter, count_value_count, limit_parameter) = match period {
        Some(DoneTasksPeriod::Range(range)) => {
            values[7] = Value::Integer(range.start);
            values[8] = Value::Integer(range.end);
            (
                "AND EXISTS(SELECT 1 FROM events completion_period \
                 WHERE completion_period.seq=t.seq \
                 AND completion_period.created_at>=?8 \
                 AND completion_period.created_at<?9)",
                9,
                10,
            )
        }
        Some(DoneTasksPeriod::Undated) => (
            "AND NOT EXISTS(SELECT 1 FROM events completion_period \
             WHERE completion_period.seq=t.seq \
             AND completion_period.created_at IS NOT NULL)",
            7,
            8,
        ),
        None => ("", 7, 8),
    };
    values[limit_parameter - 1] = Value::Integer(sqlite_id((limit + 1) as u64)?);
    let filter = format!(
        "{predicate} AND (?3 IS NULL OR t.plan_id=?3) \
         AND {column_filter} \
         {completion_filter} \
         AND (?5 IS NULL OR (t.seq,t.plan_id,t.ordinal)<(?5,?6,?7))"
    );
    let total = count(
        conn,
        &format!("SELECT count(*) FROM tasks t WHERE {filter}"),
        params_from_iter(values[..count_value_count].iter()),
    )?;
    let mut statement = conn.prepare(&format!(
        "{TASK_SELECT} WHERE {filter} ORDER BY t.seq DESC,t.plan_id DESC,t.ordinal DESC LIMIT ?{limit_parameter}"
    )).map_err(sql_error)?;
    let mut rows = statement
        .query(params_from_iter(values[..limit_parameter].iter()))
        .map_err(sql_error)?;
    let mut tasks = Vec::with_capacity((limit + 1).min(total));
    while let Some(row) = rows.next().map_err(sql_error)? {
        let plan = PlanId::new(row_number(row, 7).map_err(sql_error)?).map_err(BoardError::from)?;
        tasks.push(task_row(row, plan)?);
    }
    let next_before = if tasks.len() > limit {
        tasks.truncate(limit);
        tasks.last().map(|task| TaskCursor {
            seq: task.seq,
            id: task.id,
        })
    } else {
        None
    };
    Ok(RecentTaskWindow {
        omitted: total.saturating_sub(tasks.len()),
        tasks,
        next_before,
    })
}

fn number(value: Option<u64>) -> Result<Value, BoardError> {
    value.map_or(Ok(Value::Null), |value| {
        sqlite_id(value).map(Value::Integer)
    })
}
