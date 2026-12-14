//! Typed error enum for `tp-board` grammar, transport, host dispatch, and
//! rendering.

mod chain_queries;
#[cfg(test)]
mod tests;

use crate::board_transport::board_client_transport::{
    AmbiguousBoardWriteTimeout, BoardAdmissionBusyAdvice, BoardPreflightTimeout,
};
use chain_queries::{any_source, downcast_boxed, find_in_source};
use std::io::ErrorKind;
use tp_board_domain::{
    board_domain_error::BoardDomainError,
    board_protocol::{BoardError, BoardErrorCode},
};
use tp_board_store::board_store_error::BoardStoreError;
use tp_kernel::{
    coded_error::{CodedError, CodedFailure, RelayedError, format_chain},
    kernel_error::KernelError,
};
use tp_runtime::{daemon_transport::DaemonReplyTimeout, runtime_error::RuntimeError};

/// Typed failure returned by `tp-board` client, host, grammar, and renderer paths.
#[derive(Debug, thiserror::Error)]
pub enum BoardTransportError {
    #[error(transparent)]
    Coded(#[from] CodedError),
    #[error(transparent)]
    Relayed(#[from] RelayedError),
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    #[error(transparent)]
    Domain(#[from] BoardDomainError),
    #[error(transparent)]
    Store(#[from] BoardStoreError),
    #[error(transparent)]
    Board(Box<BoardError>),
    #[error(transparent)]
    PreflightTimeout(Box<BoardPreflightTimeout>),
    #[error(transparent)]
    AmbiguousWriteTimeout(Box<AmbiguousBoardWriteTimeout>),
    #[error(transparent)]
    AdmissionBusy(Box<BoardAdmissionBusyAdvice>),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Uuid(#[from] uuid::Error),
    #[error(transparent)]
    Utf8(#[from] std::str::Utf8Error),
    #[error(transparent)]
    ParseInt(#[from] std::num::ParseIntError),
    #[error("{message}")]
    Context {
        message: Box<str>,
        #[source]
        source: Box<Self>,
    },
    #[error("{0}")]
    Message(Box<str>),
}

const _: () = assert!(size_of::<BoardTransportError>() <= 40);

pub type Result<T> = std::result::Result<T, BoardTransportError>;

macro_rules! impl_from_boxed {
    ($($from:ty => $variant:ident),+ $(,)?) => {
        $(
            impl From<$from> for BoardTransportError {
                fn from(value: $from) -> Self {
                    Self::$variant(Box::new(value))
                }
            }
        )+
    };
}

impl_from_boxed!(
    BoardError => Board,
    BoardPreflightTimeout => PreflightTimeout,
    AmbiguousBoardWriteTimeout => AmbiguousWriteTimeout,
    BoardAdmissionBusyAdvice => AdmissionBusy,
);

impl From<DaemonReplyTimeout> for BoardTransportError {
    fn from(value: DaemonReplyTimeout) -> Self {
        Self::Runtime(value.into())
    }
}

impl From<BoardTransportError> for BoardError {
    fn from(error: BoardTransportError) -> Self {
        error.to_board_error()
    }
}

impl BoardTransportError {
    pub fn msg(message: impl Into<Box<str>>) -> Self {
        Self::Message(message.into())
    }

    pub fn context(self, message: impl Into<Box<str>>) -> Self {
        Self::Context {
            message: message.into(),
            source: Box::new(self),
        }
    }

    pub fn board_error(&self) -> Option<&BoardError> {
        match self {
            Self::Board(board) => Some(board),
            Self::Domain(domain) => domain.board_error(),
            Self::Store(store) => store.board_error(),
            Self::Context { source, .. } => source.board_error(),
            _ => find_in_source(std::error::Error::source(self), |cause| {
                downcast_boxed::<BoardError>(cause)
                    .or_else(|| downcast_boxed::<BoardStoreError>(cause)?.board_error())
                    .or_else(|| downcast_boxed::<BoardDomainError>(cause)?.board_error())
                    .or_else(|| downcast_boxed::<Self>(cause)?.board_error())
            }),
        }
    }

    pub fn reply_timeout(&self) -> Option<&DaemonReplyTimeout> {
        match self {
            Self::Runtime(runtime) => runtime.reply_timeout(),
            Self::PreflightTimeout(preflight) => Some(&preflight.timeout),
            Self::AmbiguousWriteTimeout(ambiguous) => Some(&ambiguous.timeout),
            Self::Context { source, .. } => source.reply_timeout(),
            _ => DaemonReplyTimeout::from_error(self),
        }
    }

    pub fn classify_board_error(&self) -> Option<BoardErrorCode> {
        if let Some(typed) = self.board_error() {
            return Some(typed.code);
        }
        if let Some(coded) = self.coded_error()
            && let Some(code) = BoardErrorCode::from_code(coded.code())
        {
            return Some(code);
        }
        if let Some(code) = BoardErrorCode::from_failure(self) {
            return Some(code);
        }
        match self {
            Self::Store(store) => tp_board_store::local_board::classify_store_error(store),
            Self::Context { source, .. } => source.classify_board_error(),
            _ => tp_board_store::local_board::classify_store_error(self),
        }
    }

    pub fn to_board_error(&self) -> BoardError {
        if let Some(typed) = self.board_error() {
            return typed.clone();
        }
        if let Some(coded) = self.coded_error()
            && BoardErrorCode::from_code(coded.code()).is_some()
        {
            return BoardError::from_failure(coded);
        }
        match self {
            Self::Store(store) => store.to_board_error(),
            Self::Context { source, .. } => {
                if let Some(code) = source.classify_board_error() {
                    return BoardError::new(code, format_chain(self));
                }
                BoardError::from_failure(self)
            }
            _ => tp_board_store::local_board::store_error_from_failure(self),
        }
    }

    pub fn has_io_error_kind(&self, predicate: impl Fn(ErrorKind) -> bool + Copy) -> bool {
        match self {
            Self::Io(error) => predicate(error.kind()),
            Self::Runtime(runtime) => runtime.has_io_error_kind(predicate),
            Self::Context { source, .. } => source.has_io_error_kind(predicate),
            _ => any_source(self, |cause| {
                downcast_boxed::<std::io::Error>(cause).is_some_and(|e| predicate(e.kind()))
                    || downcast_boxed::<RuntimeError>(cause)
                        .is_some_and(|e| e.has_io_error_kind(predicate))
                    || downcast_boxed::<Self>(cause).is_some_and(|e| e.has_io_error_kind(predicate))
            }),
        }
    }
}

/// Ergonomic `.context(...)` / `.with_context(...)` returning [`Result`].
#[expect(
    dead_code,
    reason = "crate-wide context helper matching tp-runtime's RuntimeContext"
)]
pub(crate) trait BoardTransportContext<T> {
    fn context(self, message: &'static str) -> Result<T>;
    fn with_context(self, f: impl FnOnce() -> String) -> Result<T>;
}

impl<T, E: Into<BoardTransportError>> BoardTransportContext<T> for std::result::Result<T, E> {
    fn context(self, message: &'static str) -> Result<T> {
        self.map_err(|error| error.into().context(message))
    }

    fn with_context(self, f: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|error| error.into().context(f()))
    }
}

impl<T> BoardTransportContext<T> for Option<T> {
    fn context(self, message: &'static str) -> Result<T> {
        self.ok_or_else(|| BoardTransportError::msg(message))
    }

    fn with_context(self, f: impl FnOnce() -> String) -> Result<T> {
        self.ok_or_else(|| BoardTransportError::msg(f()))
    }
}
