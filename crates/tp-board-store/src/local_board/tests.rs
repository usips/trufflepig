mod board_identity_tests;
mod collection_snapshot_tests;
mod commit_transaction_tests;
mod connection_lifecycle_tests;
mod project_scope_read_tests;
mod query_only_dispatch_tests;
mod wal_checkpoint_tests;

use super::*;
use tp_board_domain::board_actor::BoardRecipient;
use tp_board_domain::board_protocol::{
    AgentClaims, AuthorityRole, ClaimResume, CommitCoauthor, CommitPlanLink, FeedbackMetadata,
    TaskOrder,
};
use tp_board_domain::board_vocabulary::{EntryText, PlanText, PlanTitle};

fn actor(harness: &str, session: &str) -> BoardActor {
    BoardActor::new(
        "josh",
        "laptop",
        HarnessLabel::parse(harness).unwrap(),
        session,
    )
    .unwrap()
}

fn database() -> (LocalBoard, PathBuf) {
    let path = tp_test_support::scratch("board-storage-")
        .keep()
        .join("board.sqlite3");
    (
        LocalBoard::open_path(&path, Duration::from_secs(120)).unwrap(),
        path,
    )
}

fn new_plan(board: &mut LocalBoard, author: BoardActor, title: &str) -> BoardChange {
    let reply = board
        .handle(&BoardRequest::new(
            author,
            BoardOp::New {
                title: PlanTitle::new(title).unwrap(),
                body: PlanText::new("# Scope\noriginal").unwrap(),
                repo_key: None,
            },
        ))
        .unwrap();
    let BoardResult::Change(change) = reply.result else {
        panic!("new plan result");
    };
    *change
}

#[test]
fn local_board_immutable_revisions_cas_and_owner_authority() {
    let (mut board, path) = database();
    let created = new_plan(&mut board, actor("human", "h1"), "Trial");
    let plan = created.plan.unwrap();
    assert_eq!(created.revision.unwrap().to_string(), "P1@1");
    board
        .handle(&BoardRequest::new(
            actor("human", "h1"),
            BoardOp::Grant {
                plan: Some(plan),
                roles: vec![AuthorityRole::Decide],
                grantee: BoardRecipient::parse("claude").unwrap(),
                expires_in: None,
                note: None,
            },
        ))
        .unwrap();
    let base = tp_board_domain::board_ids::PlanRevision::new(plan, 1).unwrap();
    let proposed = board
        .handle(&BoardRequest::new(
            actor("codex", "c1"),
            BoardOp::Propose {
                supersedes: None,
                base,
                body: PlanText::new("accepted body").unwrap(),
                summary: EntryText::new("proposed").unwrap(),
            },
        ))
        .unwrap();
    let BoardResult::Change(proposed) = proposed.result else {
        panic!("proposal result");
    };
    let unauthorized = board
        .handle(&BoardRequest::new(
            actor("muse", "m1"),
            BoardOp::Accept {
                proposal: proposed.entry,
                note: None,
            },
        ))
        .unwrap_err();
    assert_eq!(unauthorized.code, BoardErrorCode::InvalidActor);
    let accepted = board
        .handle(&BoardRequest::new(
            actor("claude", "a1"),
            BoardOp::Accept {
                proposal: proposed.entry,
                note: None,
            },
        ))
        .unwrap();
    let BoardResult::Change(accepted) = accepted.result else {
        panic!("accept result");
    };
    assert_eq!(accepted.revision.unwrap().revision.get(), 2);
    let stale = board
        .handle(&BoardRequest::new(
            actor("human", "h1"),
            BoardOp::Edit {
                base,
                body: PlanText::new("stale").unwrap(),
                summary: EntryText::new("stale edit").unwrap(),
            },
        ))
        .unwrap_err();
    assert_eq!(stale.code, BoardErrorCode::StaleRevision);
    let result = board
        .handle(&BoardRequest::new(
            actor("human", "h1"),
            BoardOp::Show {
                target: BoardRef::Revision(base),
            },
        ))
        .unwrap();
    let BoardResult::Revision(revision) = result.result else {
        panic!("revision result");
    };
    assert_eq!(revision.body.as_str(), "# Scope\noriginal");
    drop(board);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn local_board_dedupe_distinguishes_target_and_snapshots_claims() {
    let (mut board, path) = database();
    let author = actor("codex", "c1");
    let p1 = new_plan(&mut board, actor("human", "h1"), "One")
        .plan
        .unwrap();
    let p2 = new_plan(&mut board, actor("human", "h1"), "Two")
        .plan
        .unwrap();
    let op = |plan| BoardOp::Post {
        target: BoardRef::Plan(plan),
        kind: EntryKind::Progress,
        body: EntryText::new("same body").unwrap(),
        to: None,
        supersedes: None,
        progress: None,
        verdict: None,
    };
    let mut first_request = BoardRequest::new(author.clone(), op(p1));
    first_request.claims = Some(AgentClaims {
        model: Some("test-model".to_owned()),
        effort: Some("xhigh".to_owned()),
    });
    let first = board.handle(&first_request).unwrap();
    let repeat = board.handle(&first_request).unwrap();
    let second = board.handle(&BoardRequest::new(author, op(p2))).unwrap();
    let BoardResult::Change(first) = first.result else {
        panic!("first");
    };
    let BoardResult::Change(repeat) = repeat.result else {
        panic!("repeat");
    };
    let BoardResult::Change(second) = second.result else {
        panic!("second");
    };
    assert!(repeat.deduplicated);
    assert_eq!(repeat.entry, first.entry);
    assert_ne!(second.entry, first.entry);
    assert_eq!(
        read_entry(&board.conn, first.entry)
            .unwrap()
            .model
            .as_deref(),
        Some("test-model")
    );
    drop(board);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn local_board_replay_upgrades_receipts_stamped_with_an_older_api() {
    let (mut board, path) = database();
    let request = BoardRequest::new(
        actor("codex", "c1"),
        BoardOp::New {
            title: PlanTitle::new("Trial").unwrap(),
            body: PlanText::new("# Scope").unwrap(),
            repo_key: None,
        },
    );
    let first = board.handle(&request).unwrap();
    assert_eq!(first.api, tp_board_domain::BOARD_API);
    let stored = rusqlite::Connection::open(&path).unwrap();
    stored.busy_timeout(Duration::from_secs(5)).unwrap();
    stored
        .execute(
            "UPDATE operation_dedupes SET reply_json=json_set(reply_json,'$.api',?1)",
            [tp_board_domain::BOARD_API - 1],
        )
        .unwrap();
    drop(stored);
    let replayed = board.handle(&request).unwrap();
    assert_eq!(replayed.api, tp_board_domain::BOARD_API);
    replayed.validate().unwrap();
    let BoardResult::Change(change) = replayed.result else {
        panic!("new plan receipt");
    };
    assert!(change.deduplicated);
    drop(board);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn sqlite_storage_failures_classify_by_typed_code() {
    for (raw, expected) in [
        (rusqlite::ffi::SQLITE_BUSY, BoardErrorCode::DatabaseLocked),
        (rusqlite::ffi::SQLITE_LOCKED, BoardErrorCode::DatabaseLocked),
        (
            rusqlite::ffi::SQLITE_CONSTRAINT,
            BoardErrorCode::InvalidState,
        ),
        (
            rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE,
            BoardErrorCode::InvalidState,
        ),
        (
            rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY,
            BoardErrorCode::InvalidState,
        ),
        (
            rusqlite::ffi::SQLITE_CORRUPT,
            BoardErrorCode::BoardUnavailable,
        ),
        (
            rusqlite::ffi::SQLITE_NOTADB,
            BoardErrorCode::BoardUnavailable,
        ),
        (rusqlite::ffi::SQLITE_TOOBIG, BoardErrorCode::InvalidBody),
        (rusqlite::ffi::SQLITE_MISMATCH, BoardErrorCode::InvalidState),
        (
            rusqlite::ffi::SQLITE_IOERR,
            BoardErrorCode::BoardUnavailable,
        ),
    ] {
        let sqlite = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(raw),
            Some("simulated storage failure".into()),
        );
        assert_eq!(sql_error(sqlite).code, expected, "{raw}");
    }
}
