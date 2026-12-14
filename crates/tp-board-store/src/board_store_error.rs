//! Typed error enum for `tp-board-store` SQLite, Git, config, marker, and
//! project adapters.

use tp_board_domain::{
    board_domain_error::BoardDomainError,
    board_protocol::{BoardError, BoardErrorCode},
};
use tp_kernel::{
    coded_error::{CodeDetail, CodedError, CodedFailure, ErrorCode, coded_error_in, format_chain},
    kernel_error::KernelError,
};
use tp_runtime::{query_deadline::QueryDeadline, runtime_error::RuntimeError};

/// Typed failure returned by `tp-board-store` adapters and queries.
#[derive(Debug, thiserror::Error)]
pub enum BoardStoreError {
    #[error(transparent)]
    Coded(#[from] CodedError),
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    #[error(transparent)]
    Domain(#[from] BoardDomainError),
    #[error(transparent)]
    Board(Box<BoardError>),
    #[error(transparent)]
    Sqlite(Box<rusqlite::Error>),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Toml(Box<toml::de::Error>),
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

const _: () = assert!(size_of::<BoardStoreError>() <= 40);

pub type Result<T> = std::result::Result<T, BoardStoreError>;

impl From<BoardError> for BoardStoreError {
    fn from(value: BoardError) -> Self {
        Self::Board(Box::new(value))
    }
}

impl From<rusqlite::Error> for BoardStoreError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(Box::new(value))
    }
}

impl From<toml::de::Error> for BoardStoreError {
    fn from(value: toml::de::Error) -> Self {
        Self::Toml(Box::new(value))
    }
}

impl From<BoardStoreError> for BoardError {
    fn from(error: BoardStoreError) -> Self {
        error.to_board_error()
    }
}

impl BoardStoreError {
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
            Self::Context { source, .. } => source.board_error(),
            _ => find_in_source(std::error::Error::source(self), |cause| {
                downcast_boxed::<BoardError>(cause)
                    .or_else(|| {
                        downcast_boxed::<BoardDomainError>(cause)
                            .and_then(BoardDomainError::board_error)
                    })
                    .or_else(|| downcast_boxed::<Self>(cause).and_then(Self::board_error))
            }),
        }
    }

    pub fn sqlite_error(&self) -> Option<&rusqlite::Error> {
        match self {
            Self::Sqlite(error) => Some(error),
            Self::Context { source, .. } => source.sqlite_error(),
            _ => find_in_source(std::error::Error::source(self), |cause| {
                downcast_boxed::<rusqlite::Error>(cause)
                    .or_else(|| downcast_boxed::<Self>(cause).and_then(Self::sqlite_error))
            }),
        }
    }

    pub fn is_sqlite_interrupted(&self) -> bool {
        if self.sqlite_error().is_some_and(|error| {
            matches!(
                error,
                rusqlite::Error::SqliteFailure(failure, _)
                    if failure.code == rusqlite::ErrorCode::OperationInterrupted
            )
        }) {
            return true;
        }
        match self {
            Self::Runtime(runtime) => runtime.is_sqlite_interrupted(),
            Self::Context { source, .. } => source.is_sqlite_interrupted(),
            _ => std::error::Error::source(self).is_some_and(QueryDeadline::is_sqlite_interrupted),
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
                crate::local_board::sqlite_board_code(sqlite),
                format_chain(self),
            );
        }
        BoardError::from_failure(self)
    }

    fn has_anywhere(&self, query: ChainQuery) -> bool {
        if self.coded_error().is_some_and(|c| query.matches_coded(c)) {
            return true;
        }
        match self {
            Self::Context { source, .. } => source.has_anywhere(query),
            Self::Runtime(runtime) => query.matches_failure(runtime),
            Self::Domain(domain) => query.matches_failure(domain),
            Self::Kernel(kernel) => query.matches_failure(kernel),
            _ => find_in_source(std::error::Error::source(self), |cause| {
                let matched = downcast_boxed::<CodedError>(cause)
                    .is_some_and(|c| query.matches_coded(c))
                    || downcast_boxed::<Self>(cause).is_some_and(|e| e.has_anywhere(query))
                    || downcast_boxed::<RuntimeError>(cause)
                        .is_some_and(|e| query.matches_failure(e))
                    || downcast_boxed::<BoardDomainError>(cause)
                        .is_some_and(|e| query.matches_failure(e))
                    || downcast_boxed::<KernelError>(cause)
                        .is_some_and(|e| query.matches_failure(e));
                matched.then_some(())
            })
            .is_some(),
        }
    }
}

pub(crate) fn downcast_boxed<'a, T: std::error::Error + 'static>(
    cause: &'a (dyn std::error::Error + 'static),
) -> Option<&'a T> {
    cause
        .downcast_ref::<T>()
        .or_else(|| cause.downcast_ref::<Box<T>>().map(Box::as_ref))
}

fn find_in_source<'a, T>(
    mut current: Option<&'a (dyn std::error::Error + 'static)>,
    mut predicate: impl FnMut(&'a (dyn std::error::Error + 'static)) -> Option<T>,
) -> Option<T> {
    while let Some(cause) = current {
        if let Some(found) = predicate(cause) {
            return Some(found);
        }
        current = cause.source();
    }
    None
}

#[derive(Clone, Copy)]
enum ChainQuery {
    Code(ErrorCode),
    Detail(CodeDetail),
}

impl ChainQuery {
    fn matches_coded(self, coded: &CodedError) -> bool {
        match self {
            Self::Code(code) => coded.code() == code,
            Self::Detail(detail) => coded.detail() == Some(detail),
        }
    }

    fn matches_failure<E: CodedFailure>(self, failure: &E) -> bool {
        match self {
            Self::Code(code) => failure.has_code_anywhere(code),
            Self::Detail(detail) => failure.has_detail_anywhere(detail),
        }
    }
}

impl CodedFailure for BoardStoreError {
    fn coded_error(&self) -> Option<&CodedError> {
        match self {
            Self::Coded(coded) => Some(coded),
            Self::Kernel(kernel) => kernel.coded_error(),
            Self::Runtime(runtime) => runtime.coded_error(),
            Self::Domain(domain) => domain.coded_error(),
            Self::Context { source, .. } => source.coded_error(),
            _ => std::error::Error::source(self).and_then(coded_error_in),
        }
    }

    fn has_code_anywhere(&self, code: ErrorCode) -> bool {
        self.has_anywhere(ChainQuery::Code(code))
    }

    fn has_detail_anywhere(&self, detail: CodeDetail) -> bool {
        self.has_anywhere(ChainQuery::Detail(detail))
    }

    fn into_error_source(self) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        match self {
            Self::Coded(coded) => Box::new(coded),
            Self::Kernel(kernel) => kernel.into_error_source(),
            Self::Runtime(runtime) => runtime.into_error_source(),
            Self::Domain(domain) => domain.into_error_source(),
            Self::Board(board) => board,
            Self::Sqlite(sqlite) => sqlite,
            other => Box::new(other),
        }
    }
}

/// Ergonomic `.context(...)` / `.with_context(...)` returning [`Result`].
#[expect(
    dead_code,
    reason = "crate-wide context helper matching tp-runtime's RuntimeContext"
)]
pub(crate) trait BoardStoreContext<T> {
    fn context(self, message: &'static str) -> Result<T>;
    fn with_context(self, f: impl FnOnce() -> String) -> Result<T>;
}

impl<T, E: Into<BoardStoreError>> BoardStoreContext<T> for std::result::Result<T, E> {
    fn context(self, message: &'static str) -> Result<T> {
        self.map_err(|error| error.into().context(message))
    }

    fn with_context(self, f: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|error| error.into().context(f()))
    }
}

impl<T> BoardStoreContext<T> for Option<T> {
    fn context(self, message: &'static str) -> Result<T> {
        self.ok_or_else(|| BoardStoreError::msg(message))
    }

    fn with_context(self, f: impl FnOnce() -> String) -> Result<T> {
        self.ok_or_else(|| BoardStoreError::msg(f()))
    }
}

#[cfg(test)]
mod tests;
