use super::*;
use tp_kernel::coded_error::{CodedFailureContext, ErrorCode};

#[test]
fn board_web_error_preserves_board_coded_sqlite_and_io_classifications() {
    let conflict = BoardWebError::from(BoardError::new(BoardErrorCode::ClaimConflict, "claimed"))
        .context("dispatch web");
    assert_eq!(
        conflict.board_error().map(|error| error.code),
        Some(BoardErrorCode::ClaimConflict)
    );
    assert_eq!(
        conflict.to_board_error().code,
        BoardErrorCode::ClaimConflict
    );

    let missing = BoardWebError::from(std::io::Error::new(ErrorKind::NotFound, "absent"))
        .context("open endpoint");
    assert!(missing.has_io_error_kind(|kind| kind == ErrorKind::NotFound));
    assert_eq!(
        missing.io_error().map(std::io::Error::kind),
        Some(ErrorKind::NotFound)
    );

    let locked =
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), None);
    let wrapped_sql = BoardWebError::from(locked).context("read schema");
    assert_eq!(
        wrapped_sql.to_board_error().code,
        BoardErrorCode::DatabaseLocked
    );

    let inner: Result<()> = Err(BoardWebError::msg("socket closed").context("probe"));
    let wrapped = BoardWebError::from(
        inner
            .with_coded_cause(|| coded!(BoardUnavailable, "web listener failed"))
            .unwrap_err(),
    );
    assert!(wrapped.has_code_anywhere(ErrorCode::BoardUnavailable));
    assert_eq!(
        wrapped.to_board_error().to_string(),
        "board_unavailable: web listener failed: probe: socket closed"
    );
    assert!(
        wrapped
            .into_error_source()
            .downcast_ref::<CodedError>()
            .is_some()
    );
}
