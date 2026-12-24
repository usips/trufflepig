//! A `pending` without a cursor stays cheap and still delivers what is owed.
use super::pending_task_question_tests::lead_with_bound_worker;
use super::*;
use rusqlite::params;
use tp_board_domain::board_protocol::PendingNoticeReason;

#[test]
fn candidate_plan_looks_up_one_question_per_event() {
    let (_directory, board) = database();
    let sql = format!("EXPLAIN QUERY PLAN {}", super::pending_candidates());
    let mut statement = board.conn.prepare(&sql).unwrap();
    let lookups = statement
        .query_map(
            params![
                1,
                "josh@laptop/codex/session1",
                "josh",
                "laptop",
                "codex",
                "session1",
                0,
                0,
                i64::MAX,
                0
            ],
            |row| row.get::<_, String>(3),
        )
        .unwrap()
        .map(|row| row.unwrap())
        .filter(|detail| {
            detail.contains("SEARCH task_question") || detail.contains("SCAN task_question")
        })
        .collect::<Vec<_>>();
    assert!(!lookups.is_empty());
    for lookup in lookups {
        assert!(
            lookup.contains("entries_sequence (seq=?") || lookup.contains("PRIMARY KEY (rowid=?)"),
            "never every question per event: {lookup}"
        );
    }
}

fn pending_without_cursor(board: &mut LocalBoard, harness: &str) -> PendingReply {
    match call(
        board,
        harness,
        BoardOp::Pending {
            after: None,
            limit: 20,
        },
    ) {
        BoardResult::Pending(reply) => *reply,
        other => panic!("unexpected {other:?}"),
    }
}

fn hello(board: &mut LocalBoard, harness: &str) {
    call(
        board,
        harness,
        BoardOp::Hello {
            model: "test model".into(),
            effort: None,
            worker: None,
        },
    );
}

#[test]
fn a_first_pending_skips_old_broadcasts_but_keeps_everything_still_owed() {
    let (_directory, mut board) = database();
    let plan = plan(&mut board);
    post(
        &mut board,
        "claude",
        plan,
        EntryKind::Note,
        "old harness broadcast",
        Some("codex"),
    );
    let identity = "josh@laptop/codex/session1";
    post(
        &mut board,
        "claude",
        plan,
        EntryKind::Note,
        "note to one session",
        Some(identity),
    );
    for recipient in ["codex", identity] {
        post(
            &mut board,
            "claude",
            plan,
            EntryKind::Question,
            &format!("open question to {recipient}"),
            Some(recipient),
        );
    }
    hello(&mut board, "codex");
    post(
        &mut board,
        "claude",
        plan,
        EntryKind::Note,
        "new harness broadcast",
        Some("codex"),
    );

    let reply = pending_without_cursor(&mut board, "codex");
    let events = reply
        .notices
        .iter()
        .filter_map(|notice| notice.event.as_ref())
        .map(|event| event.summary.as_str())
        .collect::<Vec<_>>();
    assert!(
        !events.iter().any(|text| text.contains("old harness")),
        "{events:?}"
    );
    assert!(events.iter().any(|text| text.contains("one session")));
    assert!(events.iter().any(|text| text.contains("new harness")));
    let questions = reply
        .notices
        .iter()
        .filter(|notice| notice.reason == PendingNoticeReason::Question)
        .count();
    assert_eq!(questions, 2, "questions asked before hello stay reachable");
    assert_eq!(reply.omitted, 0);
}

#[test]
fn a_worker_added_before_its_hello_is_told_without_a_cursor() {
    let (_directory, mut board) = database();
    let (task, _address) = lead_with_bound_worker(&mut board);
    let reply = pending_without_cursor(&mut board, "grok");
    assert!(reply.notices.iter().any(|notice| {
        notice.reason == PendingNoticeReason::Worker
            && notice.event.as_ref().is_some_and(|event| {
                event.kind == EntryKind::WorkerAdd && event.subject == BoardRef::Task(task)
            })
    }));
}
