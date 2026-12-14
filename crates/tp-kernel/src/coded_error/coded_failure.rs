//! Typed failure traits, context attachment, and cause-chain formatting for
//! `thiserror` library errors without `anyhow`.

use super::{CodeDetail, CodedError, ErrorCode};
use std::fmt;

/// Typed crate errors implement this trait so callers classify error codes and
/// details without matching rendered text or depending on `anyhow`.
pub trait CodedFailure: std::error::Error {
    /// Outermost [`CodedError`] carried by this error, if any.
    fn coded_error(&self) -> Option<&CodedError>;

    fn error_code(&self) -> Option<ErrorCode> {
        self.coded_error().map(CodedError::code)
    }

    fn error_detail(&self) -> Option<CodeDetail> {
        self.coded_error().and_then(CodedError::detail)
    }

    fn has_code(&self, code: ErrorCode) -> bool {
        self.error_code() == Some(code)
    }

    fn has_code_anywhere(&self, code: ErrorCode) -> bool {
        if self.coded_error().is_some_and(|coded| coded.code() == code) {
            return true;
        }
        let mut current = self.source();
        while let Some(cause) = current {
            if cause
                .downcast_ref::<CodedError>()
                .is_some_and(|coded| coded.code() == code)
            {
                return true;
            }
            current = cause.source();
        }
        false
    }

    fn has_detail_anywhere(&self, detail: CodeDetail) -> bool {
        if self
            .coded_error()
            .is_some_and(|coded| coded.detail() == Some(detail))
        {
            return true;
        }
        let mut current = self.source();
        while let Some(cause) = current {
            if cause
                .downcast_ref::<CodedError>()
                .is_some_and(|coded| coded.detail() == Some(detail))
            {
                return true;
            }
            current = cause.source();
        }
        false
    }

    /// Unwraps wrapper variants into a boxed source whose top node is
    /// [`CodedError`] when present, preserving inner codes in `.source()` chains.
    fn into_error_source(self) -> Box<dyn std::error::Error + Send + Sync + 'static>
    where
        Self: Sized + Send + Sync + 'static,
    {
        Box::new(self)
    }

    /// Wraps this failure in an outer [`CodedError`], keeping inner codes visible.
    fn wrap_coded(self, coded: impl FnOnce() -> CodedError) -> CodedError
    where
        Self: Sized + Send + Sync + 'static,
    {
        coded().caused_by_boxed(self.into_error_source())
    }
}

impl CodedFailure for CodedError {
    fn coded_error(&self) -> Option<&CodedError> {
        Some(self)
    }
}

/// Walks an error's `.source()` chain for the first [`CodedError`].
pub fn coded_error_in<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a CodedError> {
    let mut current: Option<&'a (dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = current {
        if let Some(coded) = cause.downcast_ref::<CodedError>() {
            return Some(coded);
        }
        current = cause.source();
    }
    None
}

/// Formats an error followed by its `: cause` source chain, matching `anyhow` `{:#}`.
pub struct ErrorChain<'a>(pub &'a (dyn std::error::Error + 'static));

impl fmt::Display for ErrorChain<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)?;
        let mut current = self.0.source();
        while let Some(cause) = current {
            write!(formatter, ": {cause}")?;
            current = cause.source();
        }
        Ok(())
    }
}

pub fn format_chain(error: &(dyn std::error::Error + 'static)) -> String {
    ErrorChain(error).to_string()
}

/// Attaches a [`CodedError`] to an `Error` or `Option` without `anyhow`.
pub trait CodedContext {
    type Output;
    fn with_coded_context(self, coded: impl FnOnce() -> CodedError) -> Self::Output;
}

impl<T, E: std::error::Error + Send + Sync + 'static> CodedContext for Result<T, E> {
    type Output = Result<T, CodedError>;

    fn with_coded_context(self, coded: impl FnOnce() -> CodedError) -> Self::Output {
        self.map_err(|source| coded().caused_by(source))
    }
}

impl<T> CodedContext for Option<T> {
    type Output = Result<T, CodedError>;

    fn with_coded_context(self, coded: impl FnOnce() -> CodedError) -> Self::Output {
        self.ok_or_else(coded)
    }
}

/// Attaches a [`CodedError`] to a `Result<T, E>` where `E: CodedFailure`,
/// unwrapping `E` so inner [`CodedError`] layers remain discoverable.
pub trait CodedFailureContext<T> {
    fn with_coded_cause(self, coded: impl FnOnce() -> CodedError) -> Result<T, CodedError>;
}

impl<T, E: CodedFailure + Send + Sync + 'static> CodedFailureContext<T> for Result<T, E> {
    fn with_coded_cause(self, coded: impl FnOnce() -> CodedError) -> Result<T, CodedError> {
        self.map_err(|source| source.wrap_coded(coded))
    }
}
