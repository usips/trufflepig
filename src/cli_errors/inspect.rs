//! Low-level typed-error downcasting helpers for [`crate::cli_errors`].

use std::{error::Error as StdError, fmt, io::ErrorKind};
use tp_board::BoardTransportError;
use tp_board_domain::{board_domain_error::BoardDomainError, board_protocol::BoardError};
use tp_board_store::board_store_error::BoardStoreError;
use tp_board_web::BoardWebError;
use tp_history::HistoryError;
use tp_index::IndexError;
use tp_kernel::{
    coded_error::{
        CodeDetail, CodedError, CodedFailure, ErrorCode, RelayedError, UncodedRelayedText,
    },
    kernel_error::KernelError,
};
use tp_runtime::{
    background_process::ReplacedExecutable, daemon_transport::DaemonReplyTimeout,
    query_deadline::QueryDeadline, runtime_error::RuntimeError,
};

/// Wraps an [`anyhow::Error`] as a [`StdError`] source so [`CodedError`] keeps
/// the full underlying chain downcastable without double-printing text.
#[derive(Debug)]
pub(super) struct AnyhowSource(pub(super) anyhow::Error);

impl fmt::Display for AnyhowSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl StdError for AnyhowSource {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.0.source()
    }
}

pub(super) fn unwrap_anyhow_source<'a>(
    mut cause: &'a (dyn StdError + 'static),
) -> &'a (dyn StdError + 'static) {
    while let Some(wrapped) = cause.downcast_ref::<AnyhowSource>() {
        cause = wrapped.0.as_ref();
    }
    cause
}

pub(super) fn downcast_boxed<'a, T: StdError + 'static>(
    cause: &'a (dyn StdError + 'static),
) -> Option<&'a T> {
    cause
        .downcast_ref::<T>()
        .or_else(|| cause.downcast_ref::<Box<T>>().map(Box::as_ref))
}

/// Immediate coded or uncoded-relayed layer carried transparently by one node
/// in an error chain (never recursing past `Context` nodes, which `chain()`
/// visits on subsequent steps).
pub(super) enum DirectLayer<'a> {
    Coded(&'a CodedError),
    Uncoded(&'a UncodedRelayedText),
    None,
}

macro_rules! any_downcast {
    ($cause:expr, $method:ident, $($ty:ty),+ $(,)?) => {
        $(downcast_boxed::<$ty>($cause).is_some_and(<$ty>::$method))||+
    };
    ($cause:expr, $method:ident($arg:expr), $($ty:ty),+ $(,)?) => {
        $(downcast_boxed::<$ty>($cause).is_some_and(|e| e.$method($arg)))||+
    };
}

macro_rules! first_downcast {
    ($cause:expr, $method:ident, $($ty:ty),+ $(,)?) => {{
        let mut found = None;
        $(
            if found.is_none() {
                found = downcast_boxed::<$ty>($cause).and_then(<$ty>::$method);
            }
        )+
        found
    }};
}

fn direct_relayed(relayed: &RelayedError) -> DirectLayer<'_> {
    match relayed {
        RelayedError::Coded(coded) => DirectLayer::Coded(coded),
        RelayedError::Uncoded(uncoded) => DirectLayer::Uncoded(uncoded),
    }
}

fn direct_kernel(kernel: &KernelError) -> DirectLayer<'_> {
    match kernel {
        KernelError::Coded(coded) => DirectLayer::Coded(coded),
        _ => DirectLayer::None,
    }
}

fn direct_runtime(runtime: &RuntimeError) -> DirectLayer<'_> {
    match runtime {
        RuntimeError::Coded(coded) => DirectLayer::Coded(coded),
        RuntimeError::Relayed(relayed) => direct_relayed(relayed),
        RuntimeError::UncodedRelayed(uncoded) => DirectLayer::Uncoded(uncoded),
        RuntimeError::Kernel(kernel) => direct_kernel(kernel),
        _ => DirectLayer::None,
    }
}

#[cfg(feature = "semantic")]
fn direct_semantic(semantic: &tp_semantic::SemanticError) -> DirectLayer<'_> {
    match semantic {
        tp_semantic::SemanticError::Coded(coded) => DirectLayer::Coded(coded),
        tp_semantic::SemanticError::Kernel(kernel) => direct_kernel(kernel),
        tp_semantic::SemanticError::Runtime(runtime) => direct_runtime(runtime),
        _ => DirectLayer::None,
    }
}

fn direct_index(index: &IndexError) -> DirectLayer<'_> {
    match index {
        IndexError::Coded(coded) => DirectLayer::Coded(coded),
        IndexError::Kernel(kernel) => direct_kernel(kernel),
        IndexError::Runtime(runtime) => direct_runtime(runtime),
        #[cfg(feature = "semantic")]
        IndexError::Semantic(semantic) => direct_semantic(semantic),
        _ => DirectLayer::None,
    }
}

fn direct_history(history: &HistoryError) -> DirectLayer<'_> {
    match history {
        HistoryError::Coded(coded) => DirectLayer::Coded(coded),
        HistoryError::Kernel(kernel) => direct_kernel(kernel),
        HistoryError::Runtime(runtime) => direct_runtime(runtime),
        HistoryError::Index(index) => direct_index(index),
        _ => DirectLayer::None,
    }
}

fn direct_board_domain(domain: &BoardDomainError) -> DirectLayer<'_> {
    match domain {
        BoardDomainError::Coded(coded) => DirectLayer::Coded(coded),
        BoardDomainError::Kernel(kernel) => direct_kernel(kernel),
        _ => DirectLayer::None,
    }
}

fn direct_board_store(store: &BoardStoreError) -> DirectLayer<'_> {
    match store {
        BoardStoreError::Coded(coded) => DirectLayer::Coded(coded),
        BoardStoreError::Kernel(kernel) => direct_kernel(kernel),
        BoardStoreError::Runtime(runtime) => direct_runtime(runtime),
        BoardStoreError::Domain(domain) => direct_board_domain(domain),
        _ => DirectLayer::None,
    }
}

fn direct_board_web(web: &BoardWebError) -> DirectLayer<'_> {
    match web {
        BoardWebError::Coded(coded) => DirectLayer::Coded(coded),
        BoardWebError::Kernel(kernel) => direct_kernel(kernel),
        BoardWebError::Runtime(runtime) => direct_runtime(runtime),
        BoardWebError::Domain(domain) => direct_board_domain(domain),
        BoardWebError::Store(store) => direct_board_store(store),
        _ => DirectLayer::None,
    }
}

fn direct_board_transport(transport: &BoardTransportError) -> DirectLayer<'_> {
    match transport {
        BoardTransportError::Coded(coded) => DirectLayer::Coded(coded),
        BoardTransportError::Relayed(relayed) => direct_relayed(relayed),
        BoardTransportError::Kernel(kernel) => direct_kernel(kernel),
        BoardTransportError::Runtime(runtime) => direct_runtime(runtime),
        BoardTransportError::Domain(domain) => direct_board_domain(domain),
        BoardTransportError::Store(store) => direct_board_store(store),
        _ => DirectLayer::None,
    }
}

pub(super) fn direct_layer<'a>(cause: &'a (dyn StdError + 'static)) -> DirectLayer<'a> {
    if let Some(coded) = downcast_boxed::<CodedError>(cause) {
        return DirectLayer::Coded(coded);
    }
    if let Some(uncoded) = downcast_boxed::<UncodedRelayedText>(cause) {
        return DirectLayer::Uncoded(uncoded);
    }
    macro_rules! try_direct {
        ($($ty:ty => $f:ident),+ $(,)?) => {
            $(if let Some(error) = downcast_boxed::<$ty>(cause) { return $f(error); })+
        };
    }
    #[cfg(feature = "semantic")]
    if let Some(semantic) = downcast_boxed::<tp_semantic::SemanticError>(cause) {
        return direct_semantic(semantic);
    }
    try_direct!(
        RelayedError => direct_relayed,
        KernelError => direct_kernel,
        RuntimeError => direct_runtime,
        IndexError => direct_index,
        HistoryError => direct_history,
        BoardDomainError => direct_board_domain,
        BoardStoreError => direct_board_store,
        BoardWebError => direct_board_web,
        BoardTransportError => direct_board_transport,
    );
    DirectLayer::None
}

pub(super) fn cause_has_code(cause: &(dyn StdError + 'static), code: ErrorCode) -> bool {
    if matches!(direct_layer(cause), DirectLayer::Coded(coded) if coded.code() == code) {
        return true;
    }
    #[cfg(feature = "semantic")]
    if downcast_boxed::<tp_semantic::SemanticError>(cause)
        .is_some_and(|error| error.has_code_anywhere(code))
    {
        return true;
    }
    any_downcast!(
        cause,
        has_code_anywhere(code),
        KernelError,
        RuntimeError,
        IndexError,
        HistoryError,
        BoardDomainError,
        BoardStoreError,
        BoardWebError,
        BoardTransportError,
    )
}

pub(super) fn cause_has_detail(cause: &(dyn StdError + 'static), detail: CodeDetail) -> bool {
    if matches!(direct_layer(cause), DirectLayer::Coded(coded) if coded.detail() == Some(detail)) {
        return true;
    }
    #[cfg(feature = "semantic")]
    if downcast_boxed::<tp_semantic::SemanticError>(cause)
        .is_some_and(|error| error.has_detail_anywhere(detail))
    {
        return true;
    }
    any_downcast!(
        cause,
        has_detail_anywhere(detail),
        KernelError,
        RuntimeError,
        IndexError,
        HistoryError,
        BoardDomainError,
        BoardStoreError,
        BoardWebError,
        BoardTransportError,
    )
}

pub(super) fn cause_board_error<'a>(cause: &'a (dyn StdError + 'static)) -> Option<&'a BoardError> {
    downcast_boxed::<BoardError>(cause).or_else(|| {
        first_downcast!(
            cause,
            board_error,
            BoardDomainError,
            BoardStoreError,
            BoardWebError,
            BoardTransportError,
        )
    })
}

pub(super) fn cause_reply_timeout<'a>(
    cause: &'a (dyn StdError + 'static),
) -> Option<&'a DaemonReplyTimeout> {
    downcast_boxed::<DaemonReplyTimeout>(cause)
        .or_else(|| first_downcast!(cause, reply_timeout, RuntimeError, BoardTransportError))
}

pub(super) fn cause_replaced_executable<'a>(
    cause: &'a (dyn StdError + 'static),
) -> Option<&'a ReplacedExecutable> {
    downcast_boxed::<ReplacedExecutable>(cause)
        .or_else(|| first_downcast!(cause, replaced_executable, RuntimeError, HistoryError))
}

pub(super) fn cause_has_io_kind(
    cause: &(dyn StdError + 'static),
    predicate: impl Fn(ErrorKind) -> bool + Copy,
) -> bool {
    if downcast_boxed::<std::io::Error>(cause).is_some_and(|error| predicate(error.kind())) {
        return true;
    }
    #[cfg(feature = "semantic")]
    if downcast_boxed::<tp_semantic::SemanticError>(cause)
        .is_some_and(|error| error.is_io_kind(predicate))
    {
        return true;
    }
    downcast_boxed::<BoardStoreError>(cause)
        .is_some_and(|e| matches!(e, BoardStoreError::Io(io) if predicate(io.kind())))
        || any_downcast!(
            cause,
            has_io_error_kind(predicate),
            RuntimeError,
            IndexError,
            HistoryError,
            BoardWebError,
            BoardTransportError,
        )
}

pub(super) fn cause_is_sqlite_interrupted(cause: &(dyn StdError + 'static)) -> bool {
    QueryDeadline::is_sqlite_interrupted(cause)
        || any_downcast!(
            cause,
            is_sqlite_interrupted,
            RuntimeError,
            IndexError,
            HistoryError,
            BoardStoreError,
        )
}

pub(super) fn cause_is_cache_refusal(cause: &(dyn StdError + 'static)) -> bool {
    let refusal_io = |error: &std::io::Error| {
        let kinds_match = matches!(
            error.kind(),
            ErrorKind::PermissionDenied
                | ErrorKind::ReadOnlyFilesystem
                | ErrorKind::NotADirectory
                | ErrorKind::AlreadyExists
        );
        error.raw_os_error().map_or(kinds_match, |code| {
            matches!(
                code,
                libc::EACCES | libc::EPERM | libc::EROFS | libc::ENOTDIR | libc::EEXIST
            )
        })
    };
    let refusal_sqlite = |code: rusqlite::ErrorCode| {
        code == rusqlite::ErrorCode::ReadOnly || code == rusqlite::ErrorCode::CannotOpen
    };
    downcast_boxed::<std::io::Error>(cause).is_some_and(refusal_io)
        || downcast_boxed::<rusqlite::Error>(cause).is_some_and(|error| {
            matches!(
                error,
                rusqlite::Error::SqliteFailure(failure, _) if refusal_sqlite(failure.code)
            )
        })
        || downcast_boxed::<IndexError>(cause).is_some_and(|error| {
            error.has_io_error(refusal_io) || error.is_sqlite_code(refusal_sqlite)
        })
}
