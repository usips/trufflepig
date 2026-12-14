use crate::{
    BoardTransportError,
    board_grammar::{self, BoardCommand},
    domain_answer, domain_error, prepare_client,
};
use tp_board_domain::board_protocol::{self, BoardOp};
use tp_kernel::coded_error::CodedFailure;

#[test]
fn captured_body_survives_file_changes_between_retries() {
    let directory = tp_test_support::scratch("board-transport-");
    let body_path = directory.path().join("plan.md");
    std::fs::write(&body_path, "- captured plan\n").unwrap();
    let args = vec![
        "--body".into(),
        body_path.to_string_lossy().into_owned(),
        "board".into(),
        "new".into(),
        "Trial".into(),
    ];
    let options = crate::board_test_support::parse_board_arguments(&args).unwrap();
    let prepared = prepare_client(&options).unwrap();
    std::fs::write(&body_path, "changed before replay").unwrap();
    let prepared_options = crate::board_test_support::round_trip(&prepared);
    let replay = prepare_client(&prepared_options).unwrap();
    let replay_options = crate::board_test_support::round_trip(&replay);
    let BoardCommand::Op(op) = board_grammar::parse(&replay_options, None).unwrap() else {
        panic!("expected a new plan");
    };
    let BoardOp::New { body, .. } = *op else {
        panic!("expected a new plan");
    };
    assert_eq!(body.as_str(), "- captured plan\n");
    assert!(replay_options.board.body.is_none());
}

#[test]
fn body_preflight_precedes_file_reads_and_byte_limits_precede_utf8() {
    let args: Vec<String> = [
        "--body",
        "missing-body-file",
        "board",
        "propose",
        "P0@1",
        "summary",
    ]
    .map(str::to_owned)
    .into();
    let options = crate::board_test_support::parse_board_arguments(&args).unwrap();
    let error = prepare_client(&options).unwrap_err();
    assert!(
        error.to_string().starts_with("invalid_reference:"),
        "{error:#}"
    );
    let directory = tp_test_support::scratch("board-runtime-");
    let path = directory.path().join("oversized-feedback");
    std::fs::write(&path, vec![0xff; 4097]).unwrap();
    let args = vec![
        "--body".into(),
        path.to_string_lossy().into_owned(),
        "feedback".into(),
        "blocked".into(),
        "summary".into(),
    ];
    let options = crate::board_test_support::parse_board_arguments(&args).unwrap();
    let error = prepare_client(&options).unwrap_err();
    assert!(
        error.to_string().contains("body exceeds 4096 bytes"),
        "{error:#}"
    );
}

#[test]
fn typed_transient_cause_wins_over_domain_looking_context() {
    let error = BoardTransportError::from(
        BoardTransportError::from(board_protocol::BoardError::new(
            board_protocol::BoardErrorCode::BoardUnavailable,
            "temporarily offline",
        ))
        .wrap_coded(|| coded!(InvalidBody, "context is diagnostic prose")),
    );
    assert!(!domain_error(&error));
    assert!(!domain_error(&BoardTransportError::from(
        BoardTransportError::from(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
            .wrap_coded(|| coded!(BudgetTooSmall, "diagnostic context")),
    )));
}

#[test]
fn feedback_domain_answers_are_not_queued() {
    for code in [
        "board_remote_unsupported",
        "board_api_mismatch",
        "invalid_reference",
        "usage",
        "stale_revision",
        "claim_conflict",
        "budget_too_small",
    ] {
        for prefix in ["", "daemon: ", "daemon: daemon: "] {
            assert!(domain_answer(&format!("{prefix}{code}: failure")));
        }
    }
    for message in [
        "read frame failed: invalid_body: incidental prose",
        "write failed: invalid_options: diagnostic mention",
        "unknown_code: stale_revision: detail",
        "read frame failed: invalid_body: incidental prose",
        "write failed: invalid_options: diagnostic mention",
        "unknown_code: stale_revision: detail",
        "board_unavailable: permission denied",
        "schema_newer: storage requires a newer binary",
        "daemon: read frame: broken pipe",
        "database is locked",
    ] {
        assert!(!domain_answer(message));
    }
}

#[test]
fn oversized_write_reports_size_code_instead_of_invalid_state() {
    let sqlite = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_TOOBIG),
        Some("String or BLOB exceeds size limit".into()),
    );
    let store_error = tp_board_store::BoardStoreError::from(sqlite).context("store entry");
    assert_eq!(
        tp_board_store::local_board::classify_store_error(&store_error),
        Some(board_protocol::BoardErrorCode::InvalidBody)
    );
    let error = BoardTransportError::from(store_error);
    assert!(domain_error(&error));
    let rendered = error.to_board_error().to_string();
    assert!(
        rendered.starts_with("invalid_body:"),
        "CLI shows the size error, got: {rendered}"
    );
}

#[test]
fn newer_schema_refusal_advises_upgrade() {
    let directory = tp_test_support::scratch("board-schema-");
    let config = tp_board_store::BoardConfig::for_database(directory.path().join("board.sqlite3"));
    let args: Vec<String> = ["board", "inbox"].map(str::to_owned).into();
    let options = crate::board_test_support::parse_board_arguments(&args).unwrap();
    let command = board_grammar::parse(&options, None).unwrap();
    let context = tp_kernel::request_context::RequestContext::new(None, None);
    let error = BoardTransportError::from(board_protocol::BoardError::new(
        board_protocol::BoardErrorCode::SchemaNewer,
        format!(
            "schema version 99 is newer than supported {}",
            tp_board_store::SCHEMA_VERSION
        ),
    ));
    let refusal = crate::unavailable_or_queue(
        &command,
        &options,
        &context,
        &config,
        directory.path(),
        &tp_runtime::query_deadline::QueryDeadline::start(),
        error,
    )
    .unwrap_err();
    assert_eq!(
        refusal.to_string(),
        format!(
            "schema_newer: schema version 99 is newer than supported {}; upgrade trufflepig",
            tp_board_store::SCHEMA_VERSION
        )
    );
}

#[test]
fn schema_words_in_transport_prose_do_not_advise_upgrade() {
    let directory = tp_test_support::scratch("board-schema-prose-");
    let config = tp_board_store::BoardConfig::for_database(directory.path().join("board.sqlite3"));
    let args: Vec<String> = ["board", "inbox"].map(str::to_owned).into();
    let options = crate::board_test_support::parse_board_arguments(&args).unwrap();
    let command = board_grammar::parse(&options, None).unwrap();
    let error = BoardTransportError::from(coded!(
        BoardUnavailable,
        "transport note quotes schema version 99 is newer than supported 8"
    ));
    let refusal = crate::unavailable_or_queue(
        &command,
        &options,
        &tp_kernel::request_context::RequestContext::new(None, None),
        &config,
        directory.path(),
        &tp_runtime::query_deadline::QueryDeadline::start(),
        error,
    )
    .unwrap_err();
    assert!(
        !refusal.to_string().contains("upgrade trufflepig"),
        "{refusal:#}"
    );
    assert!(refusal.to_string().contains("system ensure"), "{refusal:#}");
}
