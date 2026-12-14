use tp_board_domain::board_protocol::ReadScope;
mod feedback_authority_tests;
mod feedback_replay_tests;

use super::*;
use crate::local_board::LocalBoard;
use std::time::Duration;
use tp_board_domain::BoardBackend;
use tp_board_domain::board_actor::BoardActor;
use tp_board_domain::board_protocol::{BoardRequest, RecentCall};
use tp_board_domain::board_vocabulary::{EntryText, FeedbackImportKey};
use tp_kernel::request_context::HarnessLabel;

fn board() -> (tempfile::TempDir, LocalBoard) {
    let dir = tp_test_support::scratch("board-test-");
    let board = LocalBoard::open_path(&dir.path().join("board.sqlite3"), Duration::from_secs(1800))
        .unwrap();
    (dir, board)
}

fn actor(session: &str) -> BoardActor {
    BoardActor::new(
        "josh",
        "laptop",
        HarnessLabel::parse("codex").unwrap(),
        session,
    )
    .unwrap()
}

fn human_actor(session: &str) -> BoardActor {
    BoardActor::new(
        "josh",
        "laptop",
        HarnessLabel::parse("human").unwrap(),
        session,
    )
    .unwrap()
}

fn report(session: &str) -> BoardRequest {
    BoardRequest::new(
        actor(session),
        BoardOp::Feedback {
            kind: FeedbackKind::Wrong,
            summary: EntryText::new("result was incorrect").unwrap(),
            body: Some(
                EntryText::new("Expected the current source; received stale evidence.").unwrap(),
            ),
            plan: None,
            metadata: Box::new(FeedbackMetadata {
                version: "0.1.0".to_owned(),
                build_id: Some("1f7e4a2".to_owned()),
                cwd: "src/board".to_owned(),
                recent_calls: vec![RecentCall {
                    verb: "show".to_owned(),
                    args: vec!["sym:write".to_owned()],
                    exit_code: Some(1),
                    error_prefix: Some("stale_source".to_owned()),
                    truncated: Some(false),
                    coverage: Some("complete".to_owned()),
                }],
                ..FeedbackMetadata::default()
            }),
            import_key: Some(FeedbackImportKey::new()),
        },
    )
}

fn changed(reply: BoardReply) -> BoardChange {
    let BoardResult::Change(change) = reply.result else {
        panic!("expected change");
    };
    *change
}

#[test]
fn feedback_metadata_is_retained_and_closure_reaches_sibling_sessions() {
    let (_dir, mut board) = board();
    let request = report("original");
    let entry = changed(board.handle(&request).unwrap()).entry;
    let records = read_feedback(&board.conn, true).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].kind, FeedbackKind::Wrong);
    assert_eq!(records[0].state, FeedbackState::Open);
    assert!(
        records[0]
            .entry
            .body
            .as_str()
            .contains("received stale evidence")
    );
    assert_eq!(
        records[0].metadata.recent_calls[0].error_prefix.as_deref(),
        Some("stale_source")
    );
    let closed = changed(
        board
            .handle(&BoardRequest::new(
                human_actor("triage"),
                BoardOp::FeedbackClose {
                    entry,
                    state: FeedbackState::Fixed,
                    note: Some(EntryText::new("fixed in 1f7e4a2").unwrap()),
                },
            ))
            .unwrap(),
    );
    assert_ne!(closed.entry, entry);
    assert!(read_feedback(&board.conn, true).unwrap().is_empty());
    assert_eq!(
        read_feedback(&board.conn, false).unwrap()[0].state,
        FeedbackState::Fixed
    );
    let target: String = board
        .conn
        .query_row(
            "SELECT to_whom FROM events WHERE seq=?1",
            [sqlite_id(closed.seq.get()).unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(target, actor("original").identity());
    let inbox = BoardRequest::new(
        actor("original"),
        BoardOp::Inbox {
            scope: ReadScope::All,
            after: Some(tp_board_domain::board_ids::EventSeq::new(
                closed.seq.get() - 1,
            )),
            limit: 20,
        },
    );
    let BoardResult::Inbox(inbox) = board.handle(&inbox).unwrap().result else {
        panic!("expected inbox");
    };
    assert!(inbox.events.iter().any(|event| event.seq == closed.seq));
    assert!(
        inbox
            .events
            .iter()
            .any(|event| event.summary.as_str().contains("fixed in 1f7e4a2"))
    );
    let sibling = BoardRequest::new(
        actor("sibling-session"),
        BoardOp::Inbox {
            scope: ReadScope::All,
            after: Some(tp_board_domain::board_ids::EventSeq::new(
                closed.seq.get() - 1,
            )),
            limit: 20,
        },
    );
    let BoardResult::Inbox(sibling) = board.handle(&sibling).unwrap().result else {
        panic!("expected inbox");
    };
    assert!(
        sibling.events.iter().any(|event| event.seq == closed.seq),
        "a new session of the reporting harness keeps the outcome"
    );
}

#[test]
fn feedback_from_an_unregistered_repository_retains_its_portable_identity() {
    let (_dir, mut board) = board();
    let mut request = report("original");
    let repo = tp_board_domain::board_ids::RepoKey::parse(&"a".repeat(40)).unwrap();
    let BoardOp::Feedback { metadata, .. } = &mut request.op else {
        unreachable!()
    };
    metadata.repo_key = Some(repo.clone());
    board.handle(&request).unwrap();
    assert_eq!(
        read_feedback(&board.conn, true).unwrap()[0]
            .metadata
            .repo_key,
        Some(repo)
    );
}

#[test]
fn oversized_recent_calls_and_combined_body_are_rejected_before_mutation() {
    let (_dir, mut board) = board();
    let mut request = report("original");
    let BoardOp::Feedback { metadata, .. } = &mut request.op else {
        unreachable!()
    };
    metadata.recent_calls[0].args = vec!["x".repeat(2048)];
    assert!(board.handle(&request).is_err());
    let mut request = report("original");
    let BoardOp::Feedback { body, .. } = &mut request.op else {
        unreachable!()
    };
    *body = Some(EntryText::new("x".repeat(4096)).unwrap());
    assert!(board.handle(&request).is_err());
    assert_eq!(board.max_seq().unwrap().get(), 0);
}
