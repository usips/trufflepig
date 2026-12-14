use super::*;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use tp_board_domain::BoardBackend;
use tp_board_domain::board_ids::RepoKey;
use tp_board_domain::board_protocol::BoardRequest;

#[test]
fn done_calendar_range_pages_within_date_and_project_bounds() {
    let (_directory, mut board) = database();
    let project = RepoKey::parse(&"a".repeat(40)).unwrap();
    let other_project = RepoKey::parse(&"b".repeat(40)).unwrap();
    board
        .conn
        .execute(
            "INSERT INTO repos VALUES(?1,NULL),(?2,NULL)",
            params![project.as_str(), other_project.as_str()],
        )
        .unwrap();
    board
        .conn
        .execute(
            "INSERT INTO plan_repos VALUES(1,?1),(2,?2)",
            params![project.as_str(), other_project.as_str()],
        )
        .unwrap();

    for (ordinal, seq, done_at) in [
        (1, 3, 99),
        (2, 4, 100),
        (3, 5, 110),
        (4, 6, 120),
        (5, 7, 121),
    ] {
        add_dated_done_task(&board.conn, ordinal, seq, done_at);
    }
    board
        .conn
        .execute(
            "INSERT INTO tasks VALUES(2,1,'Other project','done',NULL,NULL,8)",
            [],
        )
        .unwrap();
    board
        .conn
        .execute(
            "INSERT INTO events(seq,plan_id,kind,subject,actor_id,summary,created_at) \
         VALUES(8,2,'task','E28',1,'summary',115)",
            [],
        )
        .unwrap();

    let scope = ReadScope::Keys(BTreeSet::from([project]));
    let period = json!({"start":100,"end":121});
    let first = calendar_page(&mut board, &scope, None, Some(&period), None, 2);
    assert_eq!(task_ids(&first), vec!["P1.4", "P1.3"]);
    assert_eq!(first["tasks"][0]["done_at"], 120);
    assert_eq!(first["omitted"], 1);
    assert_eq!(first["next_before"], json!({"seq":5,"id":"P1.3"}));

    let second = calendar_page(
        &mut board,
        &scope,
        None,
        Some(&period),
        Some(&first["next_before"]),
        2,
    );
    assert_eq!(task_ids(&second), vec!["P1.2"]);
    assert_eq!(second["tasks"][0]["done_at"], 100);
    assert_eq!(second["next_before"], Value::Null);
}

#[test]
fn done_calendar_undated_selects_current_done_without_completion_time() {
    let (_directory, mut board) = database();
    task(&board.conn, 1, 3);
    board
        .conn
        .execute("UPDATE tasks SET column_name='done' WHERE ordinal=1", [])
        .unwrap();
    task(&board.conn, 2, 4);
    entry(&board.conn, 14, 4, "task");
    board
        .conn
        .execute("UPDATE tasks SET column_name='done' WHERE ordinal=2", [])
        .unwrap();

    let undated = json!("undated");
    let page = calendar_page(
        &mut board,
        &ReadScope::Unscoped,
        None,
        Some(&undated),
        None,
        10,
    );
    assert_eq!(task_ids(&page), vec!["P1.1"]);
    assert_eq!(page["tasks"][0]["done_at"], Value::Null);
}

#[test]
fn done_calendar_plan_intersects_scope_and_requires_an_existing_plan() {
    let (_directory, mut board) = database();
    let project = RepoKey::parse(&"a".repeat(40)).unwrap();
    board
        .conn
        .execute("INSERT INTO repos VALUES(?1,NULL)", [project.as_str()])
        .unwrap();
    board
        .conn
        .execute("INSERT INTO plan_repos VALUES(1,?1)", [project.as_str()])
        .unwrap();
    board
        .conn
        .execute(
            "INSERT INTO tasks VALUES(2,1,'Second plan','done',NULL,NULL,3)",
            [],
        )
        .unwrap();
    board
        .conn
        .execute(
            "INSERT INTO events(seq,plan_id,kind,subject,actor_id,summary,created_at) \
         VALUES(3,2,'task','E23',1,'summary',200)",
            [],
        )
        .unwrap();

    let selected = calendar_page(&mut board, &ReadScope::All, Some(plan(2)), None, None, 10);
    assert_eq!(task_ids(&selected), vec!["P2.1"]);
    let outside_scope = calendar_page(
        &mut board,
        &ReadScope::Keys(BTreeSet::from([project])),
        Some(plan(2)),
        None,
        None,
        10,
    );
    assert!(task_ids(&outside_scope).is_empty());

    let error = board
        .handle(&BoardRequest::new(
            context().actor,
            serde_json::from_value(json!({
                "op":"done_tasks","scope":"all","plan":"P99",
                "period":null,"before":null,"limit":10
            }))
            .unwrap(),
        ))
        .unwrap_err();
    assert_eq!(
        error.code,
        tp_board_domain::board_protocol::BoardErrorCode::InvalidReference
    );
}

fn add_dated_done_task(conn: &rusqlite::Connection, ordinal: u64, seq: u64, done_at: i64) {
    task(conn, ordinal, seq);
    entry(conn, seq + 20, seq, "task");
    conn.execute(
        "UPDATE tasks SET column_name='done' WHERE plan_id=1 AND ordinal=?1",
        [i64::try_from(ordinal).unwrap()],
    )
    .unwrap();
    conn.execute(
        "UPDATE events SET created_at=?1 WHERE seq=?2",
        params![done_at, i64::try_from(seq).unwrap()],
    )
    .unwrap();
}

fn calendar_page(
    board: &mut LocalBoard,
    scope: &ReadScope,
    plan: Option<tp_board_domain::board_ids::PlanId>,
    period: Option<&Value>,
    before: Option<&Value>,
    limit: usize,
) -> Value {
    let operation: BoardOp = serde_json::from_value(json!({
        "op":"done_tasks", "scope":scope, "plan":plan, "period":period,
        "before":before, "limit":limit
    }))
    .unwrap();
    let reply = board
        .handle(&BoardRequest::new(context().actor, operation))
        .unwrap();
    serde_json::to_value(reply).unwrap()["result"]["data"].clone()
}

fn task_ids(page: &Value) -> Vec<&str> {
    page["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].as_str().unwrap())
        .collect()
}
