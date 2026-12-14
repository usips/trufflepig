use super::*;
use crate::board_domain_error::{BoardDomainError, Result};
use tp_kernel::coded_error::{CodedError, CodedFailureContext};

/// Types relayed text as the daemon client boundary does.
fn relayed(text: &str) -> BoardDomainError {
    CodedError::from_relayed(text.to_owned())
        .map_or_else(BoardDomainError::msg, BoardDomainError::from)
}

#[test]
fn leading_error_codes_ignore_untrusted_diagnostic_segments() {
    for message in [
        "daemon: daemon: invalid_body: text mentions : invalid_actor: nope",
        "invalid_body: text mentions : database is locked: nope",
    ] {
        let error = relayed(message).context("route request");
        assert_eq!(
            BoardErrorCode::from_failure(&error),
            Some(BoardErrorCode::InvalidBody)
        );
        assert_eq!(
            BoardErrorCode::from_error_chain(&error),
            Some(BoardErrorCode::InvalidBody)
        );
    }
    for message in [
        "failed transport: text mentions : invalid_body: nope",
        "board_unavailable_note: invalid_actor: nope",
        "daemon: failure mentions database is locked",
    ] {
        let error = relayed(message);
        assert_eq!(BoardErrorCode::from_failure(&error), None);
        assert_eq!(BoardErrorCode::from_error_chain(&error), None);
    }
    let typed = BoardError::new(BoardErrorCode::ClaimConflict, "invalid_body: quoted text");
    assert_eq!(
        BoardErrorCode::from_error_chain(&typed),
        Some(BoardErrorCode::ClaimConflict)
    );
    let wrapped = BoardDomainError::from(typed).context("dispatch board");
    assert_eq!(
        BoardErrorCode::from_failure(&wrapped),
        Some(BoardErrorCode::ClaimConflict)
    );
    assert_eq!(
        BoardErrorCode::from_error_chain(&wrapped),
        Some(BoardErrorCode::ClaimConflict)
    );
}

#[test]
fn typed_errors_win_over_conflicting_textual_contexts() {
    let error = BoardDomainError::from(BoardError::new(BoardErrorCode::ClaimConflict, "claimed"))
        .context("database is locked: while dispatching");
    assert_eq!(
        BoardErrorCode::from_failure(&error),
        Some(BoardErrorCode::ClaimConflict)
    );
    assert_eq!(
        BoardErrorCode::from_error_chain(&error),
        Some(BoardErrorCode::ClaimConflict)
    );
    assert_eq!(BoardError::from(error).code, BoardErrorCode::ClaimConflict);
    for message in [
        "database is locked",
        "daemon: database is locked",
        "daemon: daemon: database is locked",
    ] {
        assert_eq!(
            BoardErrorCode::from_failure(&relayed(message)),
            Some(BoardErrorCode::DatabaseLocked)
        );
    }
}

#[test]
fn typed_errors_preserve_domain_prefixes_and_database_lock_classification() {
    let stale = BoardError::from(coded!(StaleRevision, "expected P1@2"));
    assert_eq!(stale.code, BoardErrorCode::StaleRevision);
    assert_eq!(stale.to_string(), "stale_revision: expected P1@2");
    let contextual = BoardError::from(
        BoardDomainError::from(coded!(InvalidActor, "not steward")).context("accept proposal"),
    );
    assert_eq!(contextual.code, BoardErrorCode::InvalidActor);
    let locked = BoardError::from(relayed("database is locked"));
    assert_eq!(locked.code, BoardErrorCode::DatabaseLocked);
    let unavailable = BoardError::from(BoardDomainError::msg("unable to open database file"));
    assert_eq!(unavailable.code, BoardErrorCode::BoardUnavailable);
}

#[test]
fn coded_context_keeps_its_source_chain_in_the_board_message() {
    let inner: Result<()> = Err(BoardDomainError::msg("permission denied").context("open marker"));
    let error = BoardError::from(
        inner
            .with_coded_cause(|| coded!(BoardUnavailable, "board marker unreadable"))
            .unwrap_err(),
    );
    assert_eq!(error.code, BoardErrorCode::BoardUnavailable);
    assert_eq!(
        error.to_string(),
        "board_unavailable: board marker unreadable: open marker: permission denied"
    );
}

#[test]
fn invalid_worker_is_a_domain_error() {
    let error = BoardError::from(coded!(
        InvalidWorker,
        "worker handle helper was already used"
    ));
    assert_eq!(error.code, BoardErrorCode::InvalidWorker);
    assert_eq!(
        error.to_string(),
        "invalid_worker: worker handle helper was already used"
    );
    assert!(error.code.is_domain_answer());
}

#[test]
fn unregistered_invalid_prefixes_are_domain_options() {
    let error =
        BoardError::from(crate::board_vocabulary::AuthorityRole::parse("owner").unwrap_err());
    assert_eq!(error.code, BoardErrorCode::InvalidOptions);
    assert_eq!(
        error.to_string(),
        "invalid_options: unknown AuthorityRole 'owner'"
    );
    assert!(error.code.is_domain_answer());
    assert_eq!(
        BoardErrorCode::from_failure(&coded!(InvalidProgress, "step must be positive")),
        Some(BoardErrorCode::InvalidOptions)
    );
    let unknown = BoardError::from(relayed("unclassified_failure: detail"));
    assert_eq!(unknown.code, BoardErrorCode::BoardUnavailable);
}
