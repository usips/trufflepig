use super::*;
use tp_board_domain::board_protocol::ClaimResume;

fn create_task(board: &mut LocalBoard, plan: PlanId, title: &str) -> TaskId {
    let BoardResult::Change(change) = call(
        board,
        "human",
        BoardOp::TaskCreate {
            plan,
            title: PlanTitle::new(title).unwrap(),
            to: None,
            section: None,
        },
    ) else {
        panic!("expected task receipt");
    };
    change
        .task
        .expect("task creation includes its task reference")
}

fn post_task(
    board: &mut LocalBoard,
    harness: &str,
    task: TaskId,
    kind: EntryKind,
    body: &str,
) -> EntryId {
    let BoardResult::Change(change) = call(
        board,
        harness,
        BoardOp::Post {
            target: BoardRef::Task(task),
            kind,
            body: EntryText::new(body).unwrap(),
            to: None,
            supersedes: None,
            progress: None,
            verdict: None,
        },
    ) else {
        panic!("expected task entry receipt");
    };
    change.entry
}

fn show_task(board: &mut LocalBoard, task: TaskId) -> tp_board_domain::board_protocol::TaskView {
    let BoardResult::TaskView(view) = call(
        board,
        "codex",
        BoardOp::Show {
            target: BoardRef::Task(task),
        },
    ) else {
        panic!("expected task detail");
    };
    *view
}

#[test]
fn task_view_uses_persisted_task_refs_and_excludes_neighbor_entries() {
    let (_directory, mut board) = database();
    let plan = new_plan(&mut board);
    let task = create_task(&mut board, plan, "First task");
    let neighbor = create_task(&mut board, plan, "Neighbor task");
    let question = post_task(
        &mut board,
        "claude",
        task,
        EntryKind::Question,
        "This prose does not name the task id.",
    );
    post_task(
        &mut board,
        "muse",
        neighbor,
        EntryKind::Note,
        "Neighbor-only evidence",
    );
    post(
        &mut board,
        "muse",
        plan,
        EntryKind::Note,
        "A plan-level note is not task evidence.",
    );

    let view = show_task(&mut board, task);
    assert_eq!(view.task.id, task);
    assert_eq!(view.open_questions, 1);
    assert_eq!(view.oldest_open_question, Some(question));
    assert_eq!(view.entries.len(), 2);
    let question_entry = view
        .entries
        .iter()
        .find(|entry| entry.id == question)
        .unwrap();
    assert!(question_entry.refs.contains(&BoardRef::Task(task)));
    assert!(
        !view
            .entries
            .iter()
            .any(|entry| entry.body.to_string().contains("Neighbor-only evidence"))
    );
    assert!(
        !view
            .entries
            .iter()
            .any(|entry| entry.body.to_string().contains("plan-level note"))
    );
    assert_eq!(view.entries_omitted, 0);
    assert!(view.commits.is_empty());
}

#[test]
fn task_view_separates_the_current_holder_from_claim_history() {
    let (_directory, mut board) = database();
    let plan = new_plan(&mut board);
    let task = create_task(&mut board, plan, "Takeover history");
    for (harness, scope) in [("codex", "first holder"), ("muse", "current holder")] {
        call(
            &mut board,
            harness,
            BoardOp::ClaimTask {
                task,
                scope: Some(EntryText::new(scope).unwrap()),
                resume: ClaimResume::No,
                delegate: None,
            },
        );
        if harness == "codex" {
            call(
                &mut board,
                harness,
                BoardOp::TaskMove {
                    task,
                    column: TaskColumn::Todo,
                    to: None,
                },
            );
        }
    }

    let view = show_task(&mut board, task);
    assert_eq!(
        view.current_claim.as_ref().unwrap().actor.harness.as_str(),
        "muse"
    );
    assert_eq!(view.claim_history.len(), 1);
    assert_eq!(view.claim_history[0].actor.harness.as_str(), "codex");
    assert!(view.claim_history[0].ended_at.is_some());
    assert_eq!(view.claims_omitted, 0);
}

fn new_plan_with_title(board: &mut LocalBoard, title: &str, body: &str) -> PlanId {
    let BoardResult::Change(change) = call(
        board,
        "human",
        BoardOp::New {
            title: PlanTitle::new(title).unwrap(),
            body: PlanText::new(body).unwrap(),
            repo_key: None,
        },
    ) else {
        panic!("expected plan receipt");
    };
    change.plan.expect("plan creation includes its plan id")
}

fn insert_addressed_question(board: &LocalBoard, target: TaskId, id: i64, body: &str) -> EventSeq {
    let seq = crate::local_board::max_seq(&board.conn).unwrap().get() + 1;
    let created_at: i64 = board
        .conn
        .query_row(
            "SELECT coalesce(max(created_at),0)+10 FROM entries",
            [],
            |r| r.get(0),
        )
        .unwrap();
    board
        .conn
        .execute(
            "INSERT INTO entries(id,plan_id,kind,body,to_whom,actor_id,seq,created_at)
             VALUES(?1,1,'question',?2,?3,1,?4,?5)",
            params![id, body, target.to_string(), seq as i64, created_at],
        )
        .unwrap();
    board
        .conn
        .execute(
            "INSERT INTO events(seq,plan_id,kind,subject,actor_id,summary,created_at)
             VALUES(?1,1,'question',?2,1,?3,?4)",
            params![seq as i64, format!("E{id}"), body, created_at],
        )
        .unwrap();
    EventSeq::new(seq)
}

fn seed_lineage_entries(
    board: &mut LocalBoard,
    task_a: TaskId,
    task_b: TaskId,
) -> (EntryId, Vec<EntryId>) {
    let open_q = post_task(
        board,
        "claude",
        task_a,
        EntryKind::Question,
        "still open question",
    );
    let answered_q = post_task(
        board,
        "claude",
        task_b,
        EntryKind::Question,
        "answered question",
    );
    let reply = post(
        board,
        "codex",
        task_b.plan,
        EntryKind::Answer,
        &format!("answering {answered_q}"),
    );
    let superseded_q = post_task(board, "claude", task_b, EntryKind::Question, "old question");
    call(
        board,
        "claude",
        BoardOp::Post {
            target: BoardRef::Task(task_b),
            kind: EntryKind::Note,
            body: EntryText::new("replacement note").unwrap(),
            to: None,
            supersedes: Some(superseded_q),
            progress: None,
            verdict: None,
        },
    );
    insert_addressed_question(board, task_a, 9000, "addressed only");
    for index in 0..55 {
        post_task(
            board,
            "codex",
            task_b,
            EntryKind::Note,
            &format!("note {index}"),
        );
    }
    (open_q, vec![open_q, answered_q, reply])
}

#[test]
fn task_lineage_entries_and_questions_match_refs_addressed_replies_and_through() {
    let (_directory, mut board) = database();
    let plan_a = new_plan(&mut board);
    let plan_b = new_plan_with_title(&mut board, "Destination", "# Dest\n");
    let task_a = create_task(&mut board, plan_a, "Lineage source");
    call(
        &mut board,
        "human",
        BoardOp::TaskTransfer {
            task: task_a,
            destination: plan_b,
            note: EntryText::new("move to plan B").unwrap(),
        },
    );
    let task_b = TaskId::new(plan_b, 1).unwrap();
    let (open_q, expected_ids) = seed_lineage_entries(&mut board, task_a, task_b);
    let through = crate::local_board::max_seq(&board.conn).unwrap();
    board
        .conn
        .execute(
            "INSERT INTO entries(id,plan_id,kind,body,to_whom,actor_id,seq,created_at)
             VALUES(9999,1,'question','future question',?1,1,?2,9999)",
            params![task_b.to_string(), (through.get() + 10) as i64],
        )
        .unwrap();

    let questions = task_lineage::open_question_summary(&board.conn, task_b, through).unwrap();
    assert_eq!(questions.count, 2, "open_q + addressed-only question");
    assert_eq!(questions.oldest, Some(open_q));
    assert!(questions.oldest_at.is_some());

    board
        .conn
        .execute("DELETE FROM entries WHERE id=9999", [])
        .unwrap();
    let view = show_task(&mut board, task_b);
    assert_eq!(view.entries.len(), 50);
    assert!(view.entries_omitted > 0);
    for pair in view.entries.windows(2) {
        assert!((pair[0].seq, pair[0].id.get()) > (pair[1].seq, pair[1].id.get()));
    }
    assert_eq!(view.open_questions, 2);
    assert_eq!(view.oldest_open_question, Some(open_q));

    let mut statement = board
        .conn
        .prepare(task_lineage::TASK_ENTRIES_QUERY)
        .unwrap();
    let all_ids = statement
        .query_map(
            params![
                task_b.plan.get() as i64,
                task_b.ordinal.get() as i64,
                through.get() as i64,
                200i64
            ],
            |row| row_number(row, 0),
        )
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    for id in expected_ids {
        assert!(all_ids.contains(&id.get()), "missing lineage entry {id}");
    }
    assert!(all_ids.contains(&9000), "missing to_whom-only entry");
    assert!(!all_ids.contains(&9999), "future entry past through leaked");
}
