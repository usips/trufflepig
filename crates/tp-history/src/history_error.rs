//! Typed error enum for `tp-history` traversal, comparison, blame, staging,
//! and background history worker operations.

use std::io::ErrorKind;
use tp_index::IndexError;
use tp_kernel::{
    coded_error::{CodeDetail, CodedError, CodedFailure, ErrorCode, coded_error_in},
    kernel_error::KernelError,
};
use tp_runtime::{
    background_process::ReplacedExecutable, query_deadline::QueryDeadline,
    runtime_error::RuntimeError,
};

/// Typed failure returned by `tp-history` operations.
#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error(transparent)]
    Coded(#[from] CodedError),
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error(transparent)]
    Runtime(Box<RuntimeError>),
    #[error(transparent)]
    Index(Box<IndexError>),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Sqlite(Box<rusqlite::Error>),
    #[error(transparent)]
    Persist(Box<tempfile::PersistError>),
    #[error(transparent)]
    SystemTime(#[from] std::time::SystemTimeError),
    #[error(transparent)]
    Utf8(#[from] std::str::Utf8Error),
    #[error(transparent)]
    FromUtf8(Box<std::string::FromUtf8Error>),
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

const _: () = assert!(size_of::<HistoryError>() <= 40);

pub type Result<T> = std::result::Result<T, HistoryError>;

macro_rules! impl_from_boxed {
    ($($from:ty => $variant:ident),+ $(,)?) => {
        $(
            impl From<$from> for HistoryError {
                fn from(value: $from) -> Self {
                    Self::$variant(Box::new(value))
                }
            }
        )+
    };
}

impl_from_boxed!(
    RuntimeError => Runtime,
    IndexError => Index,
    rusqlite::Error => Sqlite,
    tempfile::PersistError => Persist,
    std::string::FromUtf8Error => FromUtf8,
);

impl HistoryError {
    pub fn msg(message: impl Into<Box<str>>) -> Self {
        Self::Message(message.into())
    }

    pub fn context(self, message: impl Into<Box<str>>) -> Self {
        Self::Context {
            message: message.into(),
            source: Box::new(self),
        }
    }

    /// Whether the outermost failure is a history or Git resource-limit refusal.
    pub fn is_resource_limited(&self) -> bool {
        match self {
            Self::Coded(coded) => coded.code() == ErrorCode::HistoryResourceLimited,
            Self::Runtime(runtime) => runtime.is_outermost_resource_limit(),
            Self::Index(index) => {
                matches!(
                    index.as_ref(),
                    IndexError::Runtime(runtime) if runtime.is_outermost_resource_limit()
                ) || matches!(
                    index.as_ref(),
                    IndexError::Coded(coded) if coded.code() == ErrorCode::HistoryResourceLimited
                )
            }
            _ => false,
        }
    }

    pub fn is_sqlite_interrupted(&self) -> bool {
        QueryDeadline::is_sqlite_interrupted(self)
            || match self {
                Self::Sqlite(error) => matches!(
                    error.as_ref(),
                    rusqlite::Error::SqliteFailure(failure, _)
                        if failure.code == rusqlite::ErrorCode::OperationInterrupted
                ),
                Self::Runtime(runtime) => runtime.is_sqlite_interrupted(),
                Self::Index(index) => index.is_sqlite_interrupted(),
                Self::Context { source, .. } => source.is_sqlite_interrupted(),
                _ => false,
            }
    }

    pub fn replaced_executable(&self) -> Option<&ReplacedExecutable> {
        match self {
            Self::Runtime(runtime) => runtime.replaced_executable(),
            Self::Context { source, .. } => source.replaced_executable(),
            _ => None,
        }
    }

    pub fn has_io_error_kind(&self, predicate: impl Fn(ErrorKind) -> bool + Copy) -> bool {
        match self {
            Self::Io(error) => predicate(error.kind()),
            Self::Persist(error) => predicate(error.error.kind()),
            Self::Runtime(runtime) => runtime.has_io_error_kind(predicate),
            Self::Index(index) => index.has_io_error_kind(predicate),
            Self::Context { source, .. } => source.has_io_error_kind(predicate),
            _ => any_source(self, |cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| predicate(error.kind()))
                    || cause
                        .downcast_ref::<RuntimeError>()
                        .is_some_and(|error| error.has_io_error_kind(predicate))
                    || cause
                        .downcast_ref::<IndexError>()
                        .is_some_and(|error| error.has_io_error_kind(predicate))
            }),
        }
    }

    fn has_coded_query(&self, query: CodedQuery) -> bool {
        match self {
            Self::Coded(coded) => {
                query.matches_coded(coded) || any_source(coded, |cause| query.matches_source(cause))
            }
            Self::Kernel(kernel) => query.matches_failure(kernel),
            Self::Runtime(runtime) => query.matches_failure(runtime.as_ref()),
            Self::Index(index) => query.matches_failure(index.as_ref()),
            Self::Context { source, .. } => source.has_coded_query(query),
            _ => any_source(self, |cause| query.matches_source(cause)),
        }
    }
}

impl CodedFailure for HistoryError {
    fn coded_error(&self) -> Option<&CodedError> {
        match self {
            Self::Coded(coded) => Some(coded),
            Self::Kernel(kernel) => kernel.coded_error(),
            Self::Runtime(runtime) => runtime.coded_error(),
            Self::Index(index) => index.coded_error(),
            Self::Context { source, .. } => source.coded_error(),
            _ => std::error::Error::source(self).and_then(coded_error_in),
        }
    }

    fn has_code_anywhere(&self, code: ErrorCode) -> bool {
        self.has_coded_query(CodedQuery::Code(code))
    }

    fn has_detail_anywhere(&self, detail: CodeDetail) -> bool {
        self.has_coded_query(CodedQuery::Detail(detail))
    }

    fn into_error_source(self) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        match self {
            Self::Coded(coded) => Box::new(coded),
            Self::Kernel(kernel) => kernel.into_error_source(),
            Self::Runtime(runtime) => runtime.into_error_source(),
            Self::Index(index) => index.into_error_source(),
            Self::Sqlite(sqlite) => sqlite,
            Self::Io(io) => Box::new(io),
            other => Box::new(other),
        }
    }
}

#[derive(Clone, Copy)]
enum CodedQuery {
    Code(ErrorCode),
    Detail(CodeDetail),
}

impl CodedQuery {
    fn matches_failure(self, failure: &(impl CodedFailure + ?Sized)) -> bool {
        match self {
            Self::Code(code) => failure.has_code_anywhere(code),
            Self::Detail(detail) => failure.has_detail_anywhere(detail),
        }
    }

    fn matches_coded(self, coded: &CodedError) -> bool {
        match self {
            Self::Code(code) => coded.code() == code,
            Self::Detail(detail) => coded.detail() == Some(detail),
        }
    }

    fn matches_source(self, cause: &(dyn std::error::Error + 'static)) -> bool {
        cause
            .downcast_ref::<CodedError>()
            .is_some_and(|coded| self.matches_coded(coded))
            || cause
                .downcast_ref::<HistoryError>()
                .is_some_and(|error| self.matches_failure(error))
            || cause
                .downcast_ref::<IndexError>()
                .is_some_and(|error| self.matches_failure(error))
            || cause
                .downcast_ref::<RuntimeError>()
                .is_some_and(|error| self.matches_failure(error))
            || cause
                .downcast_ref::<KernelError>()
                .is_some_and(|error| self.matches_failure(error))
    }
}

fn any_source(
    error: &(dyn std::error::Error + 'static),
    mut predicate: impl FnMut(&(dyn std::error::Error + 'static)) -> bool,
) -> bool {
    let mut current = error.source();
    while let Some(cause) = current {
        if predicate(cause) {
            return true;
        }
        current = cause.source();
    }
    false
}

/// Ergonomic `.context(...)` / `.with_context(...)` returning [`Result`].
pub(crate) trait HistoryContext<T> {
    fn context(self, message: &'static str) -> Result<T>;
}

impl<T, E: Into<HistoryError>> HistoryContext<T> for std::result::Result<T, E> {
    fn context(self, message: &'static str) -> Result<T> {
        self.map_err(|error| error.into().context(message))
    }
}

impl<T> HistoryContext<T> for Option<T> {
    fn context(self, message: &'static str) -> Result<T> {
        self.ok_or_else(|| HistoryError::msg(message))
    }
}
