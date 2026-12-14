//! Typed error enum for pure `tp-kernel` identity, format, path, and actor
//! validation without `anyhow`.

use crate::coded_error::{CodedError, CodedFailure, ErrorCode};

/// Typed failure returned by `tp-kernel` primitives.
#[derive(Debug, thiserror::Error)]
pub enum KernelError {
    #[error(transparent)]
    Coded(#[from] CodedError),
    #[error("invalid percent-encoded path")]
    InvalidPercentEncoding,
    #[error("NUL in path")]
    NulInPath,
    #[error(transparent)]
    Utf8(#[from] std::str::Utf8Error),
    #[error(transparent)]
    ParseInt(#[from] std::num::ParseIntError),
}

const _: () = assert!(size_of::<KernelError>() <= 24);

pub type Result<T> = std::result::Result<T, KernelError>;

impl KernelError {
    pub fn code(&self) -> Option<ErrorCode> {
        self.coded_error().map(CodedError::code)
    }
}

impl CodedFailure for KernelError {
    fn coded_error(&self) -> Option<&CodedError> {
        match self {
            Self::Coded(coded) => Some(coded),
            Self::InvalidPercentEncoding | Self::NulInPath | Self::Utf8(_) | Self::ParseInt(_) => {
                None
            }
        }
    }

    fn into_error_source(self) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        match self {
            Self::Coded(coded) => Box::new(coded),
            other => Box::new(other),
        }
    }
}
