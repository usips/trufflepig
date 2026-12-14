//! Typed board failures and their classification of crate-wide error codes.
use crate::board_domain_error::{BoardDomainError, downcast_boxed};
use serde::{Deserialize, Serialize};
use tp_kernel::{
    coded_error::{CodedError, CodedFailure, ErrorCode, format_chain},
    kernel_error::KernelError,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardErrorCode {
    StaleRevision,
    ClaimConflict,
    BoardUnavailable,
    SchemaNewer,
    BoardInitializationRequired,
    InvalidReference,
    InvalidKind,
    InvalidWorker,
    InvalidBody,
    InvalidActor,
    InvalidState,
    InvalidOptions,
    Usage,
    BoardApiMismatch,
    BoardRemoteUnsupported,
    DatabaseLocked,
    DaemonBusy,
}

impl BoardErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StaleRevision => "stale_revision",
            Self::ClaimConflict => "claim_conflict",
            Self::BoardUnavailable => "board_unavailable",
            Self::SchemaNewer => "schema_newer",
            Self::BoardInitializationRequired => "board_initialization_required",
            Self::InvalidReference => "invalid_reference",
            Self::InvalidKind => "invalid_kind",
            Self::InvalidWorker => "invalid_worker",
            Self::InvalidBody => "invalid_body",
            Self::InvalidActor => "invalid_actor",
            Self::InvalidState => "invalid_state",
            Self::InvalidOptions => "invalid_options",
            Self::Usage => "usage",
            Self::BoardApiMismatch => "board_api_mismatch",
            Self::BoardRemoteUnsupported => "board_remote_unsupported",
            Self::DatabaseLocked => "database is locked",
            Self::DaemonBusy => "daemon_busy",
        }
    }

    /// The board classification of a crate-wide code; other `invalid_*`
    /// vocabulary codes are validation answers, not storage faults.
    pub fn from_code(code: ErrorCode) -> Option<Self> {
        Some(match code {
            ErrorCode::StaleRevision => Self::StaleRevision,
            ErrorCode::ClaimConflict => Self::ClaimConflict,
            ErrorCode::BoardUnavailable => Self::BoardUnavailable,
            ErrorCode::SchemaNewer => Self::SchemaNewer,
            ErrorCode::BoardInitializationRequired => Self::BoardInitializationRequired,
            ErrorCode::InvalidReference => Self::InvalidReference,
            ErrorCode::InvalidKind => Self::InvalidKind,
            ErrorCode::InvalidWorker => Self::InvalidWorker,
            ErrorCode::InvalidBody => Self::InvalidBody,
            ErrorCode::InvalidActor => Self::InvalidActor,
            ErrorCode::InvalidState => Self::InvalidState,
            ErrorCode::InvalidOptions => Self::InvalidOptions,
            ErrorCode::Usage => Self::Usage,
            ErrorCode::BoardApiMismatch => Self::BoardApiMismatch,
            ErrorCode::BoardRemoteUnsupported => Self::BoardRemoteUnsupported,
            ErrorCode::DatabaseLocked => Self::DatabaseLocked,
            ErrorCode::DaemonBusy => Self::DaemonBusy,
            code if code.as_str().starts_with("invalid_") => Self::InvalidOptions,
            _ => return None,
        })
    }

    /// Classifies a typed [`CodedFailure`]: any [`BoardError`] in its source
    /// chain, then its outermost or chained [`CodedError`] with a board code.
    pub fn from_failure<E: CodedFailure + ?Sized>(error: &E) -> Option<Self> {
        if let Some(typed) = error.source().and_then(board_error_in_chain) {
            return Some(typed.code);
        }
        if let Some(code) = error
            .coded_error()
            .and_then(|coded| Self::from_code(coded.code()))
        {
            return Some(code);
        }
        error
            .source()
            .and_then(board_coded_error_in_chain)
            .map(|(code, _)| code)
    }

    /// Classifies an error chain: a [`BoardError`] (direct or inside
    /// [`BoardDomainError`]), then the first crate-wide code with a board code.
    pub fn from_error_chain(error: &(dyn std::error::Error + 'static)) -> Option<Self> {
        if let Some(typed) = board_error_in_chain(error) {
            return Some(typed.code);
        }
        board_coded_error_in_chain(error).map(|(code, _)| code)
    }

    pub fn is_domain_answer(self) -> bool {
        !matches!(
            self,
            Self::BoardUnavailable | Self::SchemaNewer | Self::DatabaseLocked | Self::DaemonBusy
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BoardError {
    pub code: BoardErrorCode,
    pub message: String,
}

const _: () = assert!(size_of::<BoardError>() <= 32);

impl BoardError {
    pub fn new(code: BoardErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Classifies any [`CodedFailure`] into a wire-safe [`BoardError`], keeping
    /// embedded [`BoardError`]s, coded messages with sources, or full chains.
    pub fn from_failure<E: CodedFailure + 'static>(error: &E) -> Self {
        if let Some(typed) = board_error_in_chain(error) {
            return typed.clone();
        }
        if let Some(coded) = error.coded_error()
            && let Some(code) = BoardErrorCode::from_code(coded.code())
        {
            return Self::new(code, coded_message_with_sources(coded));
        }
        if let Some((code, coded)) = board_coded_error_in_chain(error) {
            return Self::new(code, coded_message_with_sources(coded));
        }
        Self::new(BoardErrorCode::BoardUnavailable, format_chain(error))
    }
}

impl std::fmt::Display for BoardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}
impl std::error::Error for BoardError {}

fn board_error_in_chain<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a BoardError> {
    let mut current: Option<&'a (dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = current {
        if let Some(typed) = downcast_boxed::<BoardError>(cause) {
            return Some(typed);
        }
        if let Some(typed) =
            downcast_boxed::<BoardDomainError>(cause).and_then(BoardDomainError::board_error)
        {
            return Some(typed);
        }
        current = cause.source();
    }
    None
}

/// The first [`CodedError`] in `error`'s chain that has a board classification.
fn board_coded_error_in_chain<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<(BoardErrorCode, &'a CodedError)> {
    let mut current: Option<&'a (dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = current {
        let coded = downcast_boxed::<CodedError>(cause)
            .or_else(|| {
                downcast_boxed::<BoardDomainError>(cause).and_then(CodedFailure::coded_error)
            })
            .or_else(|| downcast_boxed::<KernelError>(cause).and_then(CodedFailure::coded_error));
        if let Some(coded) = coded
            && let Some(code) = BoardErrorCode::from_code(coded.code())
        {
            return Some((code, coded));
        }
        current = cause.source();
    }
    None
}

/// A coded error's message after its code, followed by its source chain as
/// `format_chain` renders it, so `with_coded_context` keeps the inner failure.
fn coded_message_with_sources(coded: &CodedError) -> String {
    let mut message = coded.message().to_owned();
    let mut cause = std::error::Error::source(coded);
    while let Some(inner) = cause {
        message.push_str(": ");
        message.push_str(&inner.to_string());
        cause = inner.source();
    }
    message
}

impl From<BoardDomainError> for BoardError {
    fn from(error: BoardDomainError) -> Self {
        Self::from_failure(&error)
    }
}

impl From<KernelError> for BoardError {
    fn from(error: KernelError) -> Self {
        Self::from_failure(&error)
    }
}

impl From<CodedError> for BoardError {
    fn from(error: CodedError) -> Self {
        Self::from_failure(&error)
    }
}
