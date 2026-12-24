//! Source-chain inspection helpers for [`IndexError`].

use super::IndexError;
use std::io::ErrorKind;
use tp_kernel::{
    coded_error::{CodeDetail, CodedError, CodedFailure, ErrorCode},
    kernel_error::KernelError,
};
use tp_runtime::{query_deadline::QueryDeadline, runtime_error::RuntimeError};

impl IndexError {
    /// The first [`rusqlite::Error`] carried by this error or its source chain.
    pub fn sqlite_error(&self) -> Option<&rusqlite::Error> {
        match self {
            Self::Sqlite(error) => Some(error),
            Self::Context { source, .. } => source.sqlite_error(),
            _ => {
                let mut current = std::error::Error::source(self);
                while let Some(cause) = current {
                    if let Some(sqlite) = cause
                        .downcast_ref::<rusqlite::Error>()
                        .or_else(|| cause.downcast_ref::<Self>().and_then(Self::sqlite_error))
                    {
                        return Some(sqlite);
                    }
                    current = cause.source();
                }
                None
            }
        }
    }

    pub fn is_sqlite_code(&self, predicate: impl Fn(rusqlite::ErrorCode) -> bool + Copy) -> bool {
        self.sqlite_error().is_some_and(|error| {
            matches!(
                error,
                rusqlite::Error::SqliteFailure(failure, _) if predicate(failure.code)
            )
        })
    }

    pub fn is_sqlite_interrupted(&self) -> bool {
        self.is_sqlite_code(|code| code == rusqlite::ErrorCode::OperationInterrupted)
            || QueryDeadline::is_sqlite_interrupted(self)
            || match self {
                Self::Runtime(runtime) => runtime.is_sqlite_interrupted(),
                Self::Context { source, .. } => source.is_sqlite_interrupted(),
                _ => any_source(self, |cause| {
                    cause
                        .downcast_ref::<Self>()
                        .is_some_and(Self::is_sqlite_interrupted)
                }),
            }
    }

    pub fn is_sqlite_cannot_open(&self) -> bool {
        self.is_sqlite_code(|code| code == rusqlite::ErrorCode::CannotOpen)
    }

    pub fn is_sqlite_corrupt(&self) -> bool {
        self.is_sqlite_code(|code| {
            matches!(
                code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
            )
        })
    }

    /// Whether stored source bytes failed their length or checksum.
    pub fn is_damaged_contents(&self) -> bool {
        match self {
            Self::DamagedContents { .. } => true,
            Self::Context { source, .. } => source.is_damaged_contents(),
            _ => false,
        }
    }

    pub fn has_io_error(&self, predicate: impl Fn(&std::io::Error) -> bool + Copy) -> bool {
        match self {
            Self::Io(error) => predicate(error),
            Self::Context { source, .. } => source.has_io_error(predicate),
            _ => any_source(self, |cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(predicate)
                    || cause
                        .downcast_ref::<Self>()
                        .is_some_and(|error| error.has_io_error(predicate))
            }),
        }
    }

    pub fn has_io_error_kind(&self, predicate: impl Fn(ErrorKind) -> bool + Copy) -> bool {
        match self {
            Self::Io(error) => predicate(error.kind()),
            Self::Runtime(runtime) => runtime.has_io_error_kind(predicate),
            #[cfg(feature = "semantic")]
            Self::Semantic(semantic) => semantic.is_io_kind(predicate),
            Self::Context { source, .. } => source.has_io_error_kind(predicate),
            _ => any_source(self, |cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| predicate(e.kind()))
                    || cause
                        .downcast_ref::<Self>()
                        .is_some_and(|e| e.has_io_error_kind(predicate))
                    || cause
                        .downcast_ref::<RuntimeError>()
                        .is_some_and(|e| e.has_io_error_kind(predicate))
            }),
        }
    }

    pub(super) fn has_coded_query(&self, query: CodedQuery) -> bool {
        match self {
            Self::Coded(coded) => {
                query.matches_coded(coded) || any_source(coded, |cause| query.matches_source(cause))
            }
            Self::Kernel(kernel) => query.matches_failure(kernel),
            Self::Runtime(runtime) => query.matches_failure(runtime),
            #[cfg(feature = "semantic")]
            Self::Semantic(semantic) => query.matches_failure(semantic.as_ref()),
            Self::Context { source, .. } => source.has_coded_query(query),
            _ => any_source(self, |cause| query.matches_source(cause)),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum CodedQuery {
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
        #[cfg(feature = "semantic")]
        if cause
            .downcast_ref::<tp_semantic::SemanticError>()
            .is_some_and(|e| self.matches_failure(e))
        {
            return true;
        }
        cause
            .downcast_ref::<CodedError>()
            .is_some_and(|c| self.matches_coded(c))
            || cause
                .downcast_ref::<IndexError>()
                .is_some_and(|e| self.matches_failure(e))
            || cause
                .downcast_ref::<RuntimeError>()
                .is_some_and(|e| self.matches_failure(e))
            || cause
                .downcast_ref::<KernelError>()
                .is_some_and(|e| self.matches_failure(e))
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
