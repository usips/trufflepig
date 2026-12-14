//! Boundary bridge between `anyhow::Error` in the root `trufflepig` crate and
//! typed `thiserror` error enums from workspace library crates.

mod inspect;

use inspect::{
    AnyhowSource, DirectLayer, cause_board_error, cause_has_code, cause_has_detail,
    cause_has_io_kind, cause_is_cache_refusal, cause_is_sqlite_interrupted,
    cause_replaced_executable, cause_reply_timeout, direct_layer, unwrap_anyhow_source,
};
use std::{io::ErrorKind, path::Path};
use tp_board::BoardTransportError;
use tp_board_domain::board_protocol::BoardErrorCode;
use tp_kernel::coded_error::{CodeDetail, CodedError, ErrorCode, codes_in_text};
use tp_runtime::{
    background_process::ReplacedExecutable,
    daemon_transport::{
        DaemonReplyTimeout, daemon_wire_protocol::DaemonReply, spool::ClaimedSpoolRequest,
    },
    query_deadline::QueryDeadline,
};

/// Attaches a [`CodedError`] to an `anyhow` failure while preserving typed
/// inner errors and cause chains across `anyhow::Error::chain`.
pub(crate) trait CodedContext {
    type Output;
    fn with_coded_context(self, coded: impl FnOnce() -> CodedError) -> Self::Output;
}

impl<T, E: Into<anyhow::Error>> CodedContext for std::result::Result<T, E> {
    type Output = anyhow::Result<T>;

    fn with_coded_context(self, coded: impl FnOnce() -> CodedError) -> Self::Output {
        self.map_err(|source| coded().caused_by(AnyhowSource(source.into())).into())
    }
}

impl<T> CodedContext for Option<T> {
    type Output = anyhow::Result<T>;

    fn with_coded_context(self, coded: impl FnOnce() -> CodedError) -> Self::Output {
        self.ok_or_else(|| coded().into())
    }
}

impl CodedContext for anyhow::Error {
    type Output = anyhow::Error;

    fn with_coded_context(self, coded: impl FnOnce() -> CodedError) -> Self::Output {
        coded().caused_by(AnyhowSource(self)).into()
    }
}

/// [`ErrorCode`] classification methods over [`anyhow::Error`].
pub(crate) trait ErrorCodeExt: Copy {
    fn is_code_of(self, error: &anyhow::Error) -> bool;
    fn is_anywhere_in(self, error: &anyhow::Error) -> bool;
    fn is_named_in(self, error: &anyhow::Error) -> bool;
}

impl ErrorCodeExt for ErrorCode {
    fn is_code_of(self, error: &anyhow::Error) -> bool {
        error_code(error) == Some(self)
    }

    fn is_anywhere_in(self, error: &anyhow::Error) -> bool {
        error
            .chain()
            .any(|cause| cause_has_code(unwrap_anyhow_source(cause), self))
    }

    fn is_named_in(self, error: &anyhow::Error) -> bool {
        named_codes(error).any(|code| code == self)
    }
}

/// [`CodeDetail`] classification methods over [`anyhow::Error`].
pub(crate) trait CodeDetailExt: Copy {
    fn is_anywhere_in(self, error: &anyhow::Error) -> bool;
}

impl CodeDetailExt for CodeDetail {
    fn is_anywhere_in(self, error: &anyhow::Error) -> bool {
        error
            .chain()
            .any(|cause| cause_has_detail(unwrap_anyhow_source(cause), self))
    }
}

/// The outermost [`CodedError`] in `error`'s chain, inspecting typed crate enums.
pub(crate) fn coded_error(error: &anyhow::Error) -> Option<&CodedError> {
    error
        .chain()
        .find_map(|cause| match direct_layer(unwrap_anyhow_source(cause)) {
            DirectLayer::Coded(coded) => Some(coded),
            _ => None,
        })
}

/// The outermost [`ErrorCode`] carried by `error`, if any.
pub(crate) fn error_code(error: &anyhow::Error) -> Option<ErrorCode> {
    coded_error(error).map(CodedError::code)
}

/// Every code `error` names, outermost first: each coded layer plus codes
/// spelled inside relayed failure text.
pub(crate) fn named_codes(error: &anyhow::Error) -> impl Iterator<Item = ErrorCode> {
    let mut found = Vec::new();
    for cause in error.chain() {
        match direct_layer(unwrap_anyhow_source(cause)) {
            DirectLayer::Coded(coded) => {
                found.push(coded.code());
                if coded.is_relayed() {
                    found.extend(codes_in_text(coded.message()));
                }
            }
            DirectLayer::Uncoded(uncoded) => {
                found.extend(codes_in_text(uncoded.as_str()));
            }
            DirectLayer::None => {}
        }
    }
    found.into_iter()
}

/// Types relayed failure text into an [`anyhow::Error`].
#[cfg(test)]
pub(crate) fn relayed_error(text: String) -> anyhow::Error {
    tp_kernel::coded_error::relayed_error(text).into()
}

/// Relabels a SQLite progress-handler interrupt as `timed_out:`.
pub(crate) fn classify_deadline(_deadline: &QueryDeadline, error: anyhow::Error) -> anyhow::Error {
    let interrupted = error
        .chain()
        .any(|cause| cause_is_sqlite_interrupted(unwrap_anyhow_source(cause)));
    if interrupted {
        error.with_coded_context(|| coded!(TimedOut, "query deadline expired"))
    } else {
        error
    }
}

/// Encodes an `anyhow` handler result as a [`DaemonReply`], preserving
/// `timed_out:` and typed [`DaemonReplyTimeout`] formatting.
pub(crate) fn daemon_reply_from_result(result: anyhow::Result<String>) -> DaemonReply {
    match result {
        Ok(output) => DaemonReply::Success { output },
        Err(error) => DaemonReply::from_failure_parts(
            ErrorCode::TimedOut.is_code_of(&error),
            reply_timeout(&error),
            format!("{error:#}"),
        ),
    }
}

/// Publishes an `anyhow` handler result to a claimed file-spool request.
pub(crate) fn answer_spooled_result(claimed: ClaimedSpoolRequest, result: anyhow::Result<String>) {
    claimed.answer_reply(&daemon_reply_from_result(result));
}

pub(crate) fn reply_timeout(error: &anyhow::Error) -> Option<&DaemonReplyTimeout> {
    error
        .chain()
        .find_map(|cause| cause_reply_timeout(unwrap_anyhow_source(cause)))
}

pub(crate) fn replaced_executable(error: &anyhow::Error) -> Option<&ReplacedExecutable> {
    error
        .chain()
        .find_map(|cause| cause_replaced_executable(unwrap_anyhow_source(cause)))
}

pub(crate) fn has_io_error_kind(
    error: &anyhow::Error,
    predicate: impl Fn(ErrorKind) -> bool + Copy,
) -> bool {
    error
        .chain()
        .any(|cause| cause_has_io_kind(unwrap_anyhow_source(cause), predicate))
}

pub(crate) fn is_local_spool_timeout(error: &anyhow::Error) -> bool {
    CodeDetail::LocalSpoolTimeout.is_anywhere_in(error)
}

pub(crate) fn is_index_warming(error: &anyhow::Error) -> bool {
    ErrorCode::IndexWarming.is_code_of(error)
}

pub(crate) fn is_index_cache_unavailable(error: &anyhow::Error) -> bool {
    !ErrorCode::TimedOut.is_anywhere_in(error)
        && CodeDetail::SelectedCacheRefusal.is_anywhere_in(error)
}

/// Adds the selected cache path and recovery options only for a cache failure.
pub(crate) fn index_cache_unavailable(cache: &Path, error: anyhow::Error) -> anyhow::Error {
    if ErrorCode::TimedOut.is_anywhere_in(&error)
        || ErrorCode::IndexCacheUnavailable.is_anywhere_in(&error)
    {
        return error;
    }
    let cache_fault = error
        .chain()
        .any(|cause| cause_is_cache_refusal(unwrap_anyhow_source(cause)));
    if cache_fault {
        error
            .context("selected result cache is unusable")
            .with_coded_context(|| {
                coded!(
                    IndexCacheUnavailable,
                    "selected cache {} is unavailable; choose a writable path with `--cache` or set `XDG_CACHE_HOME` to a writable directory. For cache-free lookup, rerun `search`, `refs`, `map`, or `show sym:NAME` with `--no-cache`, or read `show path:FILE[:START-END]` with FILE relative to the selected repository or member root",
                    cache.display()
                )
                .with_detail(CodeDetail::SelectedCacheRefusal)
            })
    } else {
        error
    }
}

/// The first layer of `error` with a board classification and its detail.
pub(crate) fn first_board_code(error: &anyhow::Error) -> Option<(BoardErrorCode, &str)> {
    error.chain().find_map(|cause| {
        let cause = unwrap_anyhow_source(cause);
        if let Some(board) = cause_board_error(cause) {
            return Some((board.code, board.message.as_str()));
        }
        if let DirectLayer::Coded(coded) = direct_layer(cause) {
            return BoardErrorCode::from_code(coded.code()).map(|code| (code, coded.message()));
        }
        None
    })
}

/// The board classification of `error`, including SQLite lock errors carried
/// by typed board errors.
pub(crate) fn board_error_code(error: &anyhow::Error) -> Option<BoardErrorCode> {
    if let Some((code, _)) = first_board_code(error) {
        return Some(code);
    }
    error.chain().find_map(|cause| {
        let cause = unwrap_anyhow_source(cause);
        cause
            .downcast_ref::<BoardTransportError>()
            .and_then(BoardTransportError::classify_board_error)
            .or_else(|| tp_board_store::local_board::classify_store_error(cause))
    })
}
