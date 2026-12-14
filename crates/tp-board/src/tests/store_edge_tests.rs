//! Cross-crate boundary tests combining `tp-board-domain`, `tp-board-store`,
//! `tp-runtime`, and `tp-board` grammar/rendering.

use crate::{board_grammar, board_render, board_test_support, unavailable_or_queue};
use tp_board_domain::{
    BoardBackend,
    board_actor::BoardActor,
    board_ids::{BoardRef, EventSeq, PlanRevision},
    board_protocol::{
        BoardError, BoardErrorCode, BoardOp, BoardReply, BoardRequest, BoardResult, FeedbackVia,
        ReadScope,
    },
    board_vocabulary::{
        ENTRY_TEXT_LIMIT, EntryText, FeedbackImportKey, FeedbackKind, PlanText, PlanTitle,
    },
};
use tp_board_store::{BoardConfig, LocalBoard};
use tp_kernel::{
    output_format::OutputFormat,
    request_context::{HarnessLabel, RequestContext},
};
use tp_runtime::{output::OutputBudget, query_deadline::QueryDeadline};

#[test]
fn maximum_escaped_entry_fits_daemon_request_frame() {
    let text = "\u{1}".repeat(ENTRY_TEXT_LIMIT);
    let args = ["board", "post", "P1", "note", text.as_str()].map(str::to_owned);
    let context = RequestContext::new(None, None);
    let encoded = tp_runtime::daemon_transport::request_encoded_size(&args, &context).unwrap();
    assert!(
        encoded > 64 * 1024,
        "fixture must exercise the raised bound"
    );
    assert!(encoded <= tp_runtime::daemon_transport::MAX_DAEMON_REQUEST_BYTES);
}

#[test]
fn daemon_reply_timeout_is_not_a_board_error() {
    let wait = std::time::Duration::from_millis(200);
    let error = crate::BoardTransportError::from(
        tp_runtime::daemon_transport::DaemonReplyTimeout::new(wait, wait),
    );
    assert_eq!(error.classify_board_error(), None);
}

#[test]
fn schema_newer_error_gives_upgrade_advice_without_system_ensure() {
    let directory = tp_test_support::scratch("board-schema-advice-");
    let database = directory.path().join("board.sqlite3");
    let config = BoardConfig::for_database(&database);
    let args: Vec<String> = ["board", "inbox"].map(str::to_owned).into();
    let options = board_test_support::parse_board_arguments(&args).unwrap();
    let command = board_grammar::parse(&options, None).unwrap();
    let error = BoardError::new(
        BoardErrorCode::SchemaNewer,
        "board schema became newer; upgrade trufflepig",
    );
    let refusal = unavailable_or_queue(
        &command,
        &options,
        &RequestContext::new(None, None),
        &config,
        directory.path(),
        &QueryDeadline::start(),
        crate::BoardTransportError::from(error),
    )
    .unwrap_err();
    assert!(
        refusal.to_string().contains("upgrade trufflepig"),
        "{refusal:#}"
    );
    assert!(
        !refusal.to_string().contains("system ensure"),
        "{refusal:#}"
    );
}

#[test]
fn proposal_grammar_accepts_supersedes_and_edit_rejects_it() {
    let args: Vec<String> = [
        "board",
        "propose",
        "P1@1",
        "--supersedes",
        "E2",
        "--body",
        "plan.md",
        "replacement",
    ]
    .map(str::to_owned)
    .to_vec();
    let options = board_test_support::parse_board_arguments(&args).unwrap();
    let command = board_grammar::parse(&options, Some("replacement body")).unwrap();
    let board_grammar::BoardCommand::Op(op) = command else {
        panic!("expected op");
    };
    assert_eq!(serde_json::to_value(op).unwrap()["supersedes"], "E2");
    let mut edit_options = options;
    edit_options.words[1] = "edit".to_owned();
    let error = board_grammar::parse(&edit_options, Some("replacement body")).unwrap_err();
    assert!(error.to_string().starts_with("invalid_options:"));
}

#[test]
fn rendered_outbox_feedback_preserves_provenance() {
    let directory = tp_test_support::scratch("board-render-outbox-");
    let config = BoardConfig::for_database(directory.path().join("board.sqlite3"));
    let mut board = LocalBoard::open(&config).unwrap();
    let actor = BoardActor::new(
        "josh",
        "laptop",
        HarnessLabel::parse("codex").unwrap(),
        "s1",
    )
    .unwrap();
    let imported = BoardRequest::new(
        actor,
        BoardOp::Feedback {
            kind: FeedbackKind::Blocked,
            summary: EntryText::new("spooled human identity claim").unwrap(),
            body: None,
            plan: None,
            metadata: Default::default(),
            import_key: Some(FeedbackImportKey::new()),
        },
    );
    board.import_feedback(&imported).unwrap();
    let reader = BoardActor::new(
        "josh",
        "laptop",
        HarnessLabel::parse("human").unwrap(),
        "h1",
    )
    .unwrap();
    let BoardResult::Inbox(inbox) = board
        .handle(&BoardRequest::new(
            reader,
            BoardOp::Inbox {
                after: Some(EventSeq::new(0)),
                scope: ReadScope::All,
                limit: 20,
            },
        ))
        .unwrap()
        .result
    else {
        panic!("expected inbox");
    };
    assert_eq!(inbox.events[0].via, Some(FeedbackVia::Outbox));
    let lines = board_render::render_reply(
        &BoardReply::new("test", BoardResult::Inbox(inbox)),
        &OutputBudget::new(4000)
            .unwrap()
            .with_format(OutputFormat::Lines),
    )
    .unwrap()
    .text;
    assert!(lines.contains("via=outbox spooled unverified"), "{lines}");
}

#[test]
fn rendered_large_proposal_preserves_full_body() {
    let directory = tp_test_support::scratch("board-render-proposal-");
    let config = BoardConfig::for_database(directory.path().join("board.sqlite3"));
    let mut board = LocalBoard::open(&config).unwrap();
    let actor = BoardActor::new(
        "josh",
        "laptop",
        HarnessLabel::parse("codex").unwrap(),
        "s1",
    )
    .unwrap();
    let BoardResult::Change(created) = board
        .handle(&BoardRequest::new(
            actor.clone(),
            BoardOp::New {
                title: PlanTitle::new("Large proposal plan").unwrap(),
                body: PlanText::new("base").unwrap(),
                repo_key: None,
            },
        ))
        .unwrap()
        .result
    else {
        panic!("expected plan");
    };
    let plan = created.plan.unwrap();
    let body = "proposal body with concrete evidence\n".repeat(850);
    let BoardResult::Change(proposed) = board
        .handle(&BoardRequest::new(
            actor.clone(),
            BoardOp::Propose {
                supersedes: None,
                base: PlanRevision::new(plan, 1).unwrap(),
                body: PlanText::new(body.clone()).unwrap(),
                summary: EntryText::new("compact proposal summary").unwrap(),
            },
        ))
        .unwrap()
        .result
    else {
        panic!("expected proposal");
    };
    let BoardResult::Entry(view) = board
        .handle(&BoardRequest::new(
            actor,
            BoardOp::Show {
                target: BoardRef::Entry(proposed.entry),
            },
        ))
        .unwrap()
        .result
    else {
        panic!("expected entry view");
    };
    let rendered = board_render::render_reply(
        &BoardReply::new("local", BoardResult::Entry(view)),
        &OutputBudget::new(32768)
            .unwrap()
            .with_format(OutputFormat::Json),
    )
    .unwrap();
    let json: serde_json::Value = serde_json::from_str(&rendered.text).unwrap();
    assert_eq!(json["result"]["data"]["proposal"]["body"], body);
}
