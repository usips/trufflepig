use super::*;
use crate::local_board::{classify_store_error, store_error_from_failure};
use tp_kernel::coded_error::CodedFailureContext;

#[test]
fn board_store_error_preserves_board_coded_and_sqlite_classifications() {
    let conflict = BoardStoreError::from(BoardError::new(BoardErrorCode::ClaimConflict, "claimed"))
        .context("dispatch board");
    assert_eq!(
        conflict.board_error().map(|error| error.code),
        Some(BoardErrorCode::ClaimConflict)
    );
    assert_eq!(
        classify_store_error(&conflict),
        Some(BoardErrorCode::ClaimConflict)
    );
    assert_eq!(
        conflict.to_board_error().code,
        BoardErrorCode::ClaimConflict
    );

    let too_big = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_TOOBIG),
        Some("String or BLOB exceeds size limit".into()),
    );
    let wrapped = BoardStoreError::from(too_big).context("store entry");
    assert_eq!(
        classify_store_error(&wrapped),
        Some(BoardErrorCode::InvalidBody)
    );
    let rendered = store_error_from_failure(&wrapped).to_string();
    assert!(
        rendered.starts_with("invalid_body: store entry:"),
        "unexpected rendering: {rendered}"
    );

    let interrupted = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
        None,
    );
    let interrupted_store = BoardStoreError::from(interrupted).context("read");
    assert!(interrupted_store.is_sqlite_interrupted());

    let inner: Result<()> = Err(BoardStoreError::msg("permission denied").context("open marker"));
    let coded = BoardStoreError::from(
        inner
            .with_coded_cause(|| coded!(BoardUnavailable, "board marker unreadable"))
            .unwrap_err(),
    );
    assert_eq!(
        coded.to_board_error().to_string(),
        "board_unavailable: board marker unreadable: open marker: permission denied"
    );
    assert!(coded.has_code_anywhere(ErrorCode::BoardUnavailable));
}
