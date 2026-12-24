//! Typed error enum for `tp-semantic` embeddings, cache, inference, and worker
//! IPC.

use rusqlite::ErrorCode as SqliteCode;
use std::io::ErrorKind;
use tp_kernel::{
    coded_error::{CodeDetail, CodedError, CodedFailure, ErrorCode, RelayedError, coded_error_in},
    kernel_error::KernelError,
};
use tp_runtime::runtime_error::RuntimeError;

#[derive(Debug, thiserror::Error)]
pub enum SemanticError {
    #[error(transparent)]
    Coded(#[from] CodedError),
    #[error(transparent)]
    Relayed(#[from] RelayedError),
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Toml(Box<toml::de::Error>),
    #[error(transparent)]
    Sqlite(Box<rusqlite::Error>),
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

const _: () = assert!(size_of::<SemanticError>() <= 40);

pub type Result<T> = std::result::Result<T, SemanticError>;

impl From<toml::de::Error> for SemanticError {
    fn from(value: toml::de::Error) -> Self {
        Self::Toml(Box::new(value))
    }
}

impl From<rusqlite::Error> for SemanticError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(Box::new(value))
    }
}

impl SemanticError {
    pub fn msg(message: impl Into<Box<str>>) -> Self {
        Self::Message(message.into())
    }

    pub fn context(self, message: impl Into<Box<str>>) -> Self {
        Self::Context {
            message: message.into(),
            source: Box::new(self),
        }
    }

    pub fn is_io_kind(&self, predicate: impl Fn(ErrorKind) -> bool + Copy) -> bool {
        match self {
            Self::Io(error) => predicate(error.kind()),
            Self::Runtime(error) => error.has_io_error_kind(predicate),
            Self::Context { source, .. } => source.is_io_kind(predicate),
            _ => any_source(self, |cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| predicate(error.kind()))
                    || cause
                        .downcast_ref::<Self>()
                        .is_some_and(|error| error.is_io_kind(predicate))
                    || cause
                        .downcast_ref::<RuntimeError>()
                        .is_some_and(|error| error.has_io_error_kind(predicate))
            }),
        }
    }

    pub fn is_sqlite_busy(&self) -> bool {
        self.is_sqlite_code(|code| {
            matches!(code, SqliteCode::DatabaseBusy | SqliteCode::DatabaseLocked)
        })
    }

    /// Whether SQLite found the database file itself malformed.
    pub fn is_sqlite_damaged(&self) -> bool {
        self.is_sqlite_code(|code| {
            matches!(code, SqliteCode::DatabaseCorrupt | SqliteCode::NotADatabase)
        })
    }

    /// Whether the database reached its page budget or the disk is full.
    pub fn is_sqlite_full(&self) -> bool {
        self.is_sqlite_code(|code| code == SqliteCode::DiskFull)
    }

    fn is_sqlite_code(&self, predicate: impl Fn(SqliteCode) -> bool + Copy) -> bool {
        let matches = |error: &rusqlite::Error| error.sqlite_error_code().is_some_and(predicate);
        match self {
            Self::Sqlite(error) => matches(error),
            Self::Context { source, .. } => source.is_sqlite_code(predicate),
            _ => any_source(self, |cause| {
                cause.downcast_ref::<rusqlite::Error>().is_some_and(matches)
                    || cause
                        .downcast_ref::<Self>()
                        .is_some_and(|error| error.is_sqlite_code(predicate))
            }),
        }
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

impl CodedFailure for SemanticError {
    fn coded_error(&self) -> Option<&CodedError> {
        match self {
            Self::Coded(coded) => Some(coded),
            Self::Relayed(relayed) => relayed.coded_error(),
            Self::Kernel(kernel) => kernel.coded_error(),
            Self::Runtime(runtime) => runtime.coded_error(),
            Self::Context { source, .. } => source.coded_error(),
            _ => std::error::Error::source(self).and_then(coded_error_in),
        }
    }

    fn has_code_anywhere(&self, code: ErrorCode) -> bool {
        if self.coded_error().is_some_and(|coded| coded.code() == code) {
            return true;
        }
        match self {
            Self::Context { source, .. } => source.has_code_anywhere(code),
            Self::Runtime(runtime) => runtime.has_code_anywhere(code),
            Self::Kernel(kernel) => kernel.has_code_anywhere(code),
            Self::Relayed(relayed) => relayed.has_code_anywhere(code),
            _ => any_source(self, |cause| {
                cause
                    .downcast_ref::<CodedError>()
                    .is_some_and(|coded| coded.code() == code)
                    || cause
                        .downcast_ref::<Self>()
                        .is_some_and(|semantic| semantic.has_code_anywhere(code))
                    || cause
                        .downcast_ref::<RuntimeError>()
                        .is_some_and(|runtime| runtime.has_code_anywhere(code))
            }),
        }
    }

    fn has_detail_anywhere(&self, detail: CodeDetail) -> bool {
        if self
            .coded_error()
            .is_some_and(|coded| coded.detail() == Some(detail))
        {
            return true;
        }
        match self {
            Self::Context { source, .. } => source.has_detail_anywhere(detail),
            Self::Runtime(runtime) => runtime.has_detail_anywhere(detail),
            Self::Kernel(kernel) => kernel.has_detail_anywhere(detail),
            Self::Relayed(relayed) => relayed.has_detail_anywhere(detail),
            _ => any_source(self, |cause| {
                cause
                    .downcast_ref::<CodedError>()
                    .is_some_and(|coded| coded.detail() == Some(detail))
                    || cause
                        .downcast_ref::<Self>()
                        .is_some_and(|semantic| semantic.has_detail_anywhere(detail))
                    || cause
                        .downcast_ref::<RuntimeError>()
                        .is_some_and(|runtime| runtime.has_detail_anywhere(detail))
            }),
        }
    }

    fn into_error_source(self) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        match self {
            Self::Coded(coded) => Box::new(coded),
            Self::Relayed(relayed) => relayed.into_error_source(),
            Self::Kernel(kernel) => kernel.into_error_source(),
            Self::Runtime(runtime) => runtime.into_error_source(),
            other => Box::new(other),
        }
    }
}

/// Ergonomic `.context(...)` / `.with_context(...)` returning [`Result`].
pub(crate) trait SemanticContext<T> {
    fn context(self, message: &'static str) -> Result<T>;
    fn with_context(self, f: impl FnOnce() -> String) -> Result<T>;
}

impl<T, E: Into<SemanticError>> SemanticContext<T> for std::result::Result<T, E> {
    fn context(self, message: &'static str) -> Result<T> {
        self.map_err(|error| error.into().context(message))
    }

    fn with_context(self, f: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|error| error.into().context(f()))
    }
}

impl<T> SemanticContext<T> for Option<T> {
    fn context(self, message: &'static str) -> Result<T> {
        self.ok_or_else(|| SemanticError::msg(message))
    }

    fn with_context(self, f: impl FnOnce() -> String) -> Result<T> {
        self.ok_or_else(|| SemanticError::msg(f()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tp_kernel::coded_error::relayed_error;

    #[test]
    fn coded_failure_delegates_and_unwraps_wrapper_variants() {
        let wrapped = SemanticError::from(coded!(SemanticUnavailable, "inner")).context("outer");
        assert_eq!(wrapped.error_code(), Some(ErrorCode::SemanticUnavailable));
        assert!(wrapped.has_code_anywhere(ErrorCode::SemanticUnavailable));

        let relayed = SemanticError::from(relayed_error("semantic_loading: warming".into()));
        assert_eq!(relayed.error_code(), Some(ErrorCode::SemanticLoading));
        assert!(
            relayed
                .into_error_source()
                .downcast_ref::<CodedError>()
                .is_some()
        );

        let runtime = SemanticError::from(RuntimeError::from(coded!(TimedOut, "expired")));
        assert_eq!(runtime.error_code(), Some(ErrorCode::TimedOut));
        assert!(
            runtime
                .into_error_source()
                .downcast_ref::<CodedError>()
                .is_some()
        );

        let kernel = SemanticError::from(KernelError::from(coded!(Usage, "bad")));
        assert_eq!(kernel.error_code(), Some(ErrorCode::Usage));
        assert!(
            kernel
                .into_error_source()
                .downcast_ref::<CodedError>()
                .is_some()
        );
    }

    #[test]
    fn io_kind_and_sqlite_busy_walk_wrappers() {
        let io = SemanticError::from(std::io::Error::new(ErrorKind::NotFound, "missing"))
            .context("open socket");
        assert!(io.is_io_kind(|kind| kind == ErrorKind::NotFound));
        assert!(!io.is_io_kind(|kind| kind == ErrorKind::PermissionDenied));

        let busy = SemanticError::from(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            None,
        ))
        .context("read cache");
        assert!(busy.is_sqlite_busy());

        let other_sql = SemanticError::from(rusqlite::Error::QueryReturnedNoRows);
        assert!(!other_sql.is_sqlite_busy());
    }
}
