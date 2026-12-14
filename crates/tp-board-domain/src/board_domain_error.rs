//! Typed error enum for pure `tp-board-domain` identifiers, actors, vocabulary,
//! and protocol validation.

use crate::board_protocol::BoardError;
use tp_kernel::{
    coded_error::{CodeDetail, CodedError, CodedFailure, ErrorCode, coded_error_in},
    kernel_error::KernelError,
};

/// Typed failure returned by `tp-board-domain` parsers and validators.
#[derive(Debug, thiserror::Error)]
pub enum BoardDomainError {
    #[error(transparent)]
    Coded(#[from] CodedError),
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error(transparent)]
    Board(Box<BoardError>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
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

const _: () = assert!(size_of::<BoardDomainError>() <= 40);

pub type Result<T> = std::result::Result<T, BoardDomainError>;

impl From<BoardError> for BoardDomainError {
    fn from(value: BoardError) -> Self {
        Self::Board(Box::new(value))
    }
}

impl BoardDomainError {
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
            Self::Context { source, .. } => source.board_error(),
            _ => {
                let mut current = std::error::Error::source(self);
                while let Some(cause) = current {
                    if let Some(board) = downcast_boxed::<BoardError>(cause)
                        .or_else(|| downcast_boxed::<Self>(cause).and_then(Self::board_error))
                    {
                        return Some(board);
                    }
                    current = cause.source();
                }
                None
            }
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

impl CodedFailure for BoardDomainError {
    fn coded_error(&self) -> Option<&CodedError> {
        match self {
            Self::Coded(coded) => Some(coded),
            Self::Kernel(kernel) => kernel.coded_error(),
            Self::Context { source, .. } => source.coded_error(),
            _ => std::error::Error::source(self).and_then(coded_error_in),
        }
    }

    fn has_code_anywhere(&self, code: ErrorCode) -> bool {
        if self.coded_error().is_some_and(|coded| coded.code() == code) {
            return true;
        }
        if let Self::Context { source, .. } = self {
            return source.has_code_anywhere(code);
        }
        let mut current = std::error::Error::source(self);
        while let Some(cause) = current {
            if downcast_boxed::<CodedError>(cause).is_some_and(|coded| coded.code() == code)
                || downcast_boxed::<Self>(cause)
                    .is_some_and(|domain| domain.has_code_anywhere(code))
                || downcast_boxed::<KernelError>(cause)
                    .is_some_and(|kernel| kernel.has_code_anywhere(code))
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
        if let Self::Context { source, .. } = self {
            return source.has_detail_anywhere(detail);
        }
        let mut current = std::error::Error::source(self);
        while let Some(cause) = current {
            if downcast_boxed::<CodedError>(cause)
                .is_some_and(|coded| coded.detail() == Some(detail))
                || downcast_boxed::<Self>(cause)
                    .is_some_and(|domain| domain.has_detail_anywhere(detail))
                || downcast_boxed::<KernelError>(cause)
                    .is_some_and(|kernel| kernel.has_detail_anywhere(detail))
            {
                return true;
            }
            current = cause.source();
        }
        false
    }

    fn into_error_source(self) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        match self {
            Self::Coded(coded) => Box::new(coded),
            Self::Kernel(kernel) => kernel.into_error_source(),
            Self::Board(board) => board,
            other => Box::new(other),
        }
    }
}
