use super::*;
use tp_kernel::coded_error::{CodedFailureContext, ErrorCode, relayed_error};

#[test]
fn board_transport_error_preserves_board_relayed_timeout_and_store_codes() {
    let conflict =
        BoardTransportError::from(BoardError::new(BoardErrorCode::ClaimConflict, "claimed"))
            .context("dispatch");
    assert_eq!(
        conflict.classify_board_error(),
        Some(BoardErrorCode::ClaimConflict)
    );
    assert_eq!(
        conflict.to_board_error().code,
        BoardErrorCode::ClaimConflict
    );

    let relayed =
        BoardTransportError::from(relayed_error("daemon: daemon_busy: queue full".into()));
    assert_eq!(relayed.error_code(), Some(ErrorCode::DaemonBusy));
    assert!(
        relayed
            .into_error_source()
            .downcast_ref::<CodedError>()
            .is_some()
    );

    let timeout = BoardTransportError::from(DaemonReplyTimeout::new(
        std::time::Duration::from_secs(1),
        std::time::Duration::from_secs(1),
    ))
    .context("probe");
    assert!(timeout.reply_timeout().is_some());

    let inner: Result<()> = Err(BoardTransportError::msg("socket denied").context("connect"));
    let wrapped = BoardTransportError::from(
        inner
            .with_coded_cause(|| coded!(BoardUnavailable, "router unreachable"))
            .unwrap_err(),
    );
    assert!(wrapped.has_code_anywhere(ErrorCode::BoardUnavailable));
    assert_eq!(
        wrapped.to_board_error().to_string(),
        "board_unavailable: router unreachable: connect: socket denied"
    );
}
