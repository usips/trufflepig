//! Typed error enum for `tp-board-web` HTTP transport, endpoint discovery,
//! token/lock management, and board adapters.

mod chain_queries;
#[cfg(test)]
mod tests;

use chain_queries::{any_source, downcast_boxed, find_in_source};
use std::io::ErrorKind;
use tp_board_domain::{
    board_domain_error::BoardDomainError,
    board_protocol::{BoardError, BoardErrorCode},
};
use tp_board_store::board_store_error::BoardStoreError;
use tp_kernel::{
    coded_error::{CodedError, CodedFailure, format_chain},
    kernel_error::KernelError,
};
use tp_runtime::runtime_error::RuntimeError;

/// Typed failure returned by `tp-board-web` setup, serving, and link probes.
#[derive(Debug, thiserror::Error)]
pub enum BoardWebError {
    #[error(transparent)]
    Coded(#[from] CodedError),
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
    Sqlite(Box<rusqlite::Error>),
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

const _: () = assert!(size_of::<BoardWebError>() <= 40);

pub type Result<T> = std::result::Result<T, BoardWebError>;

impl From<BoardError> for BoardWebError {
    fn from(value: BoardError) -> Self {
        Self::Board(Box::new(value))
    }
}

impl From<rusqlite::Error> for BoardWebError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(Box::new(value))
    }
}

impl From<BoardWebError> for BoardError {
    fn from(error: BoardWebError) -> Self {
        error.to_board_error()
    }
}

impl BoardWebError {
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

    pub fn sqlite_error(&self) -> Option<&rusqlite::Error> {
        match self {
            Self::Sqlite(error) => Some(error),
            Self::Store(store) => store.sqlite_error(),
            Self::Context { source, .. } => source.sqlite_error(),
            _ => find_in_source(std::error::Error::source(self), |cause| {
                downcast_boxed::<rusqlite::Error>(cause)
                    .or_else(|| downcast_boxed::<BoardStoreError>(cause)?.sqlite_error())
                    .or_else(|| downcast_boxed::<Self>(cause)?.sqlite_error())
            }),
        }
    }

    pub fn io_error(&self) -> Option<&std::io::Error> {
        match self {
            Self::Io(error) => Some(error),
            Self::Context { source, .. } => source.io_error(),
            _ => find_in_source(std::error::Error::source(self), |cause| {
                downcast_boxed::<std::io::Error>(cause)
                    .or_else(|| downcast_boxed::<Self>(cause)?.io_error())
            }),
        }
    }

    pub fn has_io_error_kind(&self, predicate: impl Fn(ErrorKind) -> bool + Copy) -> bool {
        self.io_error().is_some_and(|e| predicate(e.kind()))
            || match self {
                Self::Runtime(runtime) => runtime.has_io_error_kind(predicate),
                Self::Context { source, .. } => source.has_io_error_kind(predicate),
                _ => any_source(self, |cause| {
                    downcast_boxed::<RuntimeError>(cause)
                        .is_some_and(|e| e.has_io_error_kind(predicate))
                        || downcast_boxed::<Self>(cause)
                            .is_some_and(|e| e.has_io_error_kind(predicate))
                }),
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
        if let Some(sqlite) = self.sqlite_error() {
            return BoardError::new(
                tp_board_store::local_board::sqlite_board_code(sqlite),
                format_chain(self),
            );
        }
        BoardError::from_failure(self)
    }
}

/// Ergonomic `.context(...)` / `.with_context(...)` returning [`Result`].
#[expect(
    dead_code,
    reason = "crate-wide context helper matching tp-runtime's RuntimeContext"
)]
pub(crate) trait BoardWebContext<T> {
    fn context(self, message: &'static str) -> Result<T>;
    fn with_context(self, f: impl FnOnce() -> String) -> Result<T>;
}

impl<T, E: Into<BoardWebError>> BoardWebContext<T> for std::result::Result<T, E> {
    fn context(self, message: &'static str) -> Result<T> {
        self.map_err(|error| error.into().context(message))
    }

    fn with_context(self, f: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|error| error.into().context(f()))
    }
}

impl<T> BoardWebContext<T> for Option<T> {
    fn context(self, message: &'static str) -> Result<T> {
        self.ok_or_else(|| BoardWebError::msg(message))
    }

    fn with_context(self, f: impl FnOnce() -> String) -> Result<T> {
        self.ok_or_else(|| BoardWebError::msg(f()))
    }
}
