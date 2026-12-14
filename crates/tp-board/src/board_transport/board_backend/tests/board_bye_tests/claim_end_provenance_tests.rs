use super::*;
use std::time::Duration;
use tp_board_domain::board_actor::BoardActor;
use tp_board_domain::board_ids::{BoardRef, EntryId, EventSeq, PlanId, TaskId};
use tp_board_domain::board_protocol::{
    BoardOp, BoardReply, BoardRequest, BoardResult, ByeOutcome, ClaimResume, ReadScope,
    WorkerAddress, WorkerHandle,
};
use tp_board_domain::board_vocabulary::{EntryKind, EntryText, PlanText, PlanTitle, WorkerRole};

mod nested_lifecycle_tests;

fn call(fixture: &ByeFixture, actor: &BoardActor, op: BoardOp) -> BoardReply {
    fixture
        .host
        .handle_by(
            &BoardRequest::new(actor.clone(), op),
            &QueryDeadline::after(Duration::from_secs(5)),
        )
        .unwrap()
}

fn new_plan(fixture: &ByeFixture, actor: &BoardActor, title: &str) -> PlanId {
    let reply = call(
        fixture,
        actor,
        BoardOp::New {
            title: PlanTitle::new(title).unwrap(),
            body: PlanText::new("plan body").unwrap(),
            repo_key: None,
        },
    );
    let BoardResult::Change(change) = reply.result else {
        panic!("expected plan creation change");
    };
    change.plan.expect("new plan has a plan ID")
}

fn new_task(fixture: &ByeFixture, actor: &BoardActor, plan: PlanId, title: &str) -> TaskId {
    let reply = call(
        fixture,
        actor,
        BoardOp::TaskCreate {
            plan,
            title: PlanTitle::new(title).unwrap(),
            to: None,
            section: None,
        },
    );
    let BoardResult::Change(change) = reply.result else {
        panic!("expected task creation change");
    };
    change.task.expect("new task has a task ID")
}

fn claim(fixture: &ByeFixture, actor: &BoardActor, task: TaskId) -> EntryId {
    let reply = call(
        fixture,
        actor,
        BoardOp::ClaimTask {
            task,
            scope: Some(EntryText::new("lead scope").unwrap()),
            resume: ClaimResume::No,
            delegate: None,
        },
    );
    let BoardResult::Change(change) = reply.result else {
        panic!("expected claim change");
    };
    change.entry
}

fn add_worker(
    fixture: &ByeFixture,
    manager: &BoardActor,
    task: TaskId,
    handle_text: &str,
) -> WorkerAddress {
    let handle = WorkerHandle::parse(handle_text).unwrap();
    let address = WorkerAddress::new(task, handle.clone()).unwrap();
    call(
        fixture,
        manager,
        BoardOp::WorkerAdd(Box::new(tp_board_domain::board_protocol::WorkerAddOp {
            task,
            handle,
            role: WorkerRole::Code,
            model: "gpt-6-luna".into(),
            effort: Some("xhigh".into()),
            scope: EntryText::new("implement the assigned files").unwrap(),
            files: vec!["crates/tp-board/src/lib.rs".into()],
        })),
    );
    address
}

fn claim_end_state(
    conn: &rusqlite::Connection,
    claim_start: EntryId,
) -> (Option<i64>, Option<String>) {
    conn.query_row(
        "SELECT ended_at,end_reason FROM claims WHERE entry_id=?1",
        [i64::try_from(claim_start.get()).unwrap()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

fn worker_end_state(
    conn: &rusqlite::Connection,
    task: TaskId,
    handle: &str,
) -> (Option<i64>, Option<String>) {
    conn.query_row(
        "SELECT ended_at,end_reason FROM claim_workers WHERE plan_id=?1 AND task_ordinal=?2 AND handle=?3",
        rusqlite::params![
            i64::try_from(task.plan.get()).unwrap(),
            i64::try_from(task.ordinal.get()).unwrap(),
            handle
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

#[derive(Clone, Copy)]
struct ByeReceipt {
    entry: EntryId,
    seq: EventSeq,
}

#[derive(Clone, Copy)]
struct ClaimRef {
    plan: PlanId,
    task: TaskId,
    start: EntryId,
}

fn assert_plan_feed_has_bye(
    fixture: &ByeFixture,
    actor: &BoardActor,
    plan: PlanId,
    bye: ByeReceipt,
) {
    let reply = call(
        fixture,
        actor,
        BoardOp::Feed {
            plan: Some(plan),
            scope: ReadScope::All,
            after: None,
            through: None,
            limit: 50,
        },
    );
    let BoardResult::Feed(feed) = reply.result else {
        panic!("expected plan feed");
    };
    let bye_events = feed
        .events
        .iter()
        .filter(|event| event.kind == EntryKind::Bye)
        .collect::<Vec<_>>();
    assert_eq!(
        bye_events.len(),
        1,
        "{plan} should expose the shared bye once"
    );
    let event = bye_events[0];
    assert_eq!(event.plan, None);
    assert_eq!(event.subject, BoardRef::Entry(bye.entry));
    assert_eq!(event.seq, bye.seq);
    assert_eq!(event.actor, *actor);
}

fn assert_claim_end_provenance(
    fixture: &ByeFixture,
    conn: &rusqlite::Connection,
    actor: &BoardActor,
    claim_ref: ClaimRef,
    bye: ByeReceipt,
) {
    let reply = call(
        fixture,
        actor,
        BoardOp::Entries(Box::new(tp_board_domain::board_protocol::EntriesQuery {
            plan: Some(claim_ref.plan),
            kind: Some(EntryKind::Claim),
            harness: None,
            user: None,
            host: None,
            task: Some(claim_ref.task),
            references: Some(claim_ref.start),
            after: None,
            before: None,
            through: Some(bye.seq),
            limit: 50,
        })),
    );
    let BoardResult::Entries(page) = reply.result else {
        panic!("expected task entries");
    };
    let end_entries = page
        .entries
        .iter()
        .filter(|entry| entry.refs.contains(&BoardRef::Entry(claim_ref.start)))
        .collect::<Vec<_>>();
    assert_eq!(
        end_entries.len(),
        1,
        "{} should have one linked end entry",
        claim_ref.task
    );
    let end = end_entries[0];
    assert_eq!(end.plan, Some(claim_ref.plan));
    assert_eq!(end.kind, EntryKind::Claim);
    assert_eq!(end.seq, bye.seq);
    assert_eq!(end.actor, *actor);
    assert!(end.refs.contains(&BoardRef::Task(claim_ref.task)));
    assert!(end.refs.contains(&BoardRef::Entry(bye.entry)));
    assert!(end.body.as_str().contains("reason=session_ended"));
    let (ended_at, end_reason) = claim_end_state(conn, claim_ref.start);
    assert_eq!(end_reason.as_deref(), Some("session_ended"));
    assert_eq!(ended_at, Some(end.created_at));
}

#[test]
fn bye_links_each_claim_end_to_its_start_and_is_visible_in_each_affected_plan_feed() {
    let fixture = ByeFixture::new();
    let config = BoardConfig::for_database(&fixture.database);
    let lead = config.actor(Some("claude"), Some("lead-session")).unwrap();
    call(
        &fixture,
        &lead,
        BoardOp::Hello {
            model: "opus".into(),
            effort: None,
            worker: None,
        },
    );

    let first_plan = new_plan(&fixture, &lead, "First plan");
    let first_task = new_task(&fixture, &lead, first_plan, "First task");
    let second_task = new_task(&fixture, &lead, first_plan, "Second task");
    let second_plan = new_plan(&fixture, &lead, "Second plan");
    let third_task = new_task(&fixture, &lead, second_plan, "Third task");
    let claims = [
        ClaimRef {
            plan: first_plan,
            task: first_task,
            start: claim(&fixture, &lead, first_task),
        },
        ClaimRef {
            plan: first_plan,
            task: second_task,
            start: claim(&fixture, &lead, second_task),
        },
        ClaimRef {
            plan: second_plan,
            task: third_task,
            start: claim(&fixture, &lead, third_task),
        },
    ];

    let reply = call(&fixture, &lead, BoardOp::Bye);
    let BoardResult::Bye(bye) = reply.result else {
        panic!("expected bye result");
    };
    assert_eq!(bye.outcome, ByeOutcome::Ended);
    let receipt = ByeReceipt {
        entry: bye.entry.expect("ended bye has an entry"),
        seq: bye.seq.expect("ended bye has a sequence"),
    };
    let conn = rusqlite::Connection::open(&fixture.database).unwrap();

    for plan in [first_plan, second_plan] {
        assert_plan_feed_has_bye(&fixture, &lead, plan, receipt);
    }
    for claim_ref in claims {
        assert_claim_end_provenance(&fixture, &conn, &lead, claim_ref, receipt);
    }

    let rows_after_bye = fixture.rows();
    let repeated = call(&fixture, &lead, BoardOp::Bye);
    let BoardResult::Bye(repeated) = repeated.result else {
        panic!("expected repeated bye result");
    };
    assert_eq!(repeated.outcome, ByeOutcome::AlreadyEnded);
    assert_eq!(repeated.entry, Some(receipt.entry));
    assert_eq!(repeated.seq, Some(receipt.seq));
    assert_eq!(fixture.rows(), rows_after_bye);
}

#[test]
fn child_worker_bye_does_not_end_the_lead_claim() {
    let fixture = ByeFixture::new();
    let config = BoardConfig::for_database(&fixture.database);
    let lead = config.actor(Some("claude"), Some("lead-session")).unwrap();
    call(
        &fixture,
        &lead,
        BoardOp::Hello {
            model: "opus".into(),
            effort: None,
            worker: None,
        },
    );
    let plan = new_plan(&fixture, &lead, "Worker bye plan");
    let task = new_task(&fixture, &lead, plan, "Lead task");
    let claim_start = claim(&fixture, &lead, task);
    let handle = WorkerHandle::parse("child").unwrap();
    let worker_address = WorkerAddress::new(task, handle.clone()).unwrap();
    call(
        &fixture,
        &lead,
        BoardOp::WorkerAdd(Box::new(tp_board_domain::board_protocol::WorkerAddOp {
            task,
            handle,
            role: WorkerRole::Code,
            model: "gpt-6-luna".into(),
            effort: Some("xhigh".into()),
            scope: EntryText::new("worker scope").unwrap(),
            files: vec!["crates/tp-board/src/lib.rs".into()],
        })),
    );

    let child = config.actor(Some("claude"), Some("child-session")).unwrap();
    call(
        &fixture,
        &child,
        BoardOp::Hello {
            model: "gpt-6-luna".into(),
            effort: Some("xhigh".into()),
            worker: Some(worker_address),
        },
    );
    let child_bye = call(&fixture, &child, BoardOp::Bye);
    let BoardResult::Bye(child_bye) = child_bye.result else {
        panic!("expected child bye result");
    };
    assert_eq!(child_bye.outcome, ByeOutcome::Ended);

    let conn = rusqlite::Connection::open(&fixture.database).unwrap();
    let claim_row: (Option<i64>, Option<String>) = conn
        .query_row(
            "SELECT ended_at,end_reason FROM claims WHERE entry_id=?1",
            [i64::try_from(claim_start.get()).unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(claim_row, (None, None));
    let end_entries: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM entries WHERE plan_id=?1 AND kind='claim' AND body LIKE '%reason=session_ended%'",
            [i64::try_from(plan.get()).unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(end_entries, 0);
}
