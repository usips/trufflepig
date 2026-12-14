//! Typed error enum for `tp-runtime` OS, Git, transport, budget, and config
//! adapters without `anyhow`.

use crate::background_process::ReplacedExecutable;
use crate::daemon_transport::DaemonReplyTimeout;
use crate::git_runner::{GitCommandFailed, ResourceLimitExceeded};
use std::io::ErrorKind;
use tp_kernel::{
    coded_error::{
        CodeDetail, CodedError, CodedFailure, ErrorCode, RelayedError, UncodedRelayedText,
        coded_error_in,
    },
    kernel_error::KernelError,
};

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error(transparent)]
    Coded(#[from] CodedError),
    #[error(transparent)]
    Relayed(#[from] RelayedError),
    #[error(transparent)]
    UncodedRelayed(#[from] UncodedRelayedText),
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error(transparent)]
    ReplyTimeout(Box<DaemonReplyTimeout>),
    #[error(transparent)]
    ReplacedExecutable(Box<ReplacedExecutable>),
    #[error(transparent)]
    GitCommand(Box<GitCommandFailed>),
    #[error(transparent)]
    ResourceLimit(#[from] ResourceLimitExceeded),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Toml(Box<toml::de::Error>),
    #[error(transparent)]
    Sqlite(Box<rusqlite::Error>),
    #[error(transparent)]
    Uuid(#[from] uuid::Error),
    #[error(transparent)]
    Utf8(#[from] std::str::Utf8Error),
    #[error(transparent)]
    ParseInt(#[from] std::num::ParseIntError),
    #[error(transparent)]
    StripPrefix(#[from] std::path::StripPrefixError),
    #[error("{message}")]
    Context {
        message: Box<str>,
        #[source]
        source: Box<Self>,
    },
    #[error("{0}")]
    Message(Box<str>),
}

const _: () = assert!(size_of::<RuntimeError>() <= 40);

pub type Result<T> = std::result::Result<T, RuntimeError>;

impl From<DaemonReplyTimeout> for RuntimeError {
    fn from(value: DaemonReplyTimeout) -> Self {
        Self::ReplyTimeout(Box::new(value))
    }
}

impl From<ReplacedExecutable> for RuntimeError {
    fn from(value: ReplacedExecutable) -> Self {
        Self::ReplacedExecutable(Box::new(value))
    }
}

impl From<GitCommandFailed> for RuntimeError {
    fn from(value: GitCommandFailed) -> Self {
        Self::GitCommand(Box::new(value))
    }
}

impl From<toml::de::Error> for RuntimeError {
    fn from(value: toml::de::Error) -> Self {
        Self::Toml(Box::new(value))
    }
}

impl From<rusqlite::Error> for RuntimeError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(Box::new(value))
    }
}

impl RuntimeError {
    pub fn msg(message: impl Into<Box<str>>) -> Self {
        Self::Message(message.into())
    }

    pub fn context(self, message: impl Into<Box<str>>) -> Self {
        Self::Context {
            message: message.into(),
            source: Box::new(self),
        }
    }

    pub fn reply_timeout(&self) -> Option<&DaemonReplyTimeout> {
        match self {
            Self::ReplyTimeout(timeout) => Some(timeout),
            Self::Context { source, .. } => source.reply_timeout(),
            _ => None,
        }
    }

    pub fn replaced_executable(&self) -> Option<&ReplacedExecutable> {
        match self {
            Self::ReplacedExecutable(replaced) => Some(replaced),
            Self::Context { source, .. } => source.replaced_executable(),
            _ => None,
        }
    }

    pub fn git_command_failed(&self) -> Option<&GitCommandFailed> {
        match self {
            Self::GitCommand(failed) => Some(failed),
            Self::Context { source, .. } => source.git_command_failed(),
            _ => None,
        }
    }

    pub fn is_outermost_resource_limit(&self) -> bool {
        matches!(self, Self::ResourceLimit(_)) || self.has_code(ErrorCode::HistoryResourceLimited)
    }

    pub fn is_sqlite_interrupted(&self) -> bool {
        match self {
            Self::Sqlite(error) => matches!(
                error.as_ref(),
                rusqlite::Error::SqliteFailure(failure, _)
                    if failure.code == rusqlite::ErrorCode::OperationInterrupted
            ),
            Self::Context { source, .. } => source.is_sqlite_interrupted(),
            _ => false,
        }
    }

    pub fn has_io_error_kind(&self, predicate: impl Fn(ErrorKind) -> bool + Copy) -> bool {
        match self {
            Self::Io(error) => predicate(error.kind()),
            Self::Context { source, .. } => source.has_io_error_kind(predicate),
            _ => {
                let mut current = std::error::Error::source(self);
                while let Some(cause) = current {
                    if cause
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|error| predicate(error.kind()))
                    {
                        return true;
                    }
                    if cause
                        .downcast_ref::<Self>()
                        .is_some_and(|error| error.has_io_error_kind(predicate))
                    {
                        return true;
                    }
                    current = cause.source();
                }
                false
            }
        }
    }

    pub fn uncoded_relayed(&self) -> Option<&UncodedRelayedText> {
        match self {
            Self::UncodedRelayed(text) => Some(text),
            Self::Relayed(RelayedError::Uncoded(text)) => Some(text),
            Self::Context { source, .. } => source.uncoded_relayed(),
            _ => None,
        }
    }
}

impl CodedFailure for RuntimeError {
    fn coded_error(&self) -> Option<&CodedError> {
        match self {
            Self::Coded(coded) => Some(coded),
            Self::Relayed(relayed) => relayed.coded_error(),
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
            if cause
                .downcast_ref::<CodedError>()
                .is_some_and(|coded| coded.code() == code)
            {
                return true;
            }
            if cause
                .downcast_ref::<Self>()
                .is_some_and(|runtime| runtime.has_code_anywhere(code))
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
            if cause
                .downcast_ref::<CodedError>()
                .is_some_and(|coded| coded.detail() == Some(detail))
            {
                return true;
            }
            if cause
                .downcast_ref::<Self>()
                .is_some_and(|runtime| runtime.has_detail_anywhere(detail))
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
            Self::Relayed(relayed) => relayed.into_error_source(),
            Self::UncodedRelayed(uncoded) => Box::new(uncoded),
            Self::Kernel(kernel) => kernel.into_error_source(),
            Self::ReplyTimeout(timeout) => timeout,
            Self::ReplacedExecutable(replaced) => replaced,
            Self::GitCommand(failed) => failed,
            Self::ResourceLimit(limit) => Box::new(limit),
            other => Box::new(other),
        }
    }
}

/// Ergonomic `.context(...)` / `.with_context(...)` returning [`Result`].
pub(crate) trait RuntimeContext<T> {
    fn context(self, message: &'static str) -> Result<T>;
    fn with_context(self, f: impl FnOnce() -> String) -> Result<T>;
}

impl<T, E: Into<RuntimeError>> RuntimeContext<T> for std::result::Result<T, E> {
    fn context(self, message: &'static str) -> Result<T> {
        self.map_err(|error| error.into().context(message))
    }

    fn with_context(self, f: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|error| error.into().context(f()))
    }
}

impl<T> RuntimeContext<T> for Option<T> {
    fn context(self, message: &'static str) -> Result<T> {
        self.ok_or_else(|| RuntimeError::msg(message))
    }

    fn with_context(self, f: impl FnOnce() -> String) -> Result<T> {
        self.ok_or_else(|| RuntimeError::msg(f()))
    }
}
