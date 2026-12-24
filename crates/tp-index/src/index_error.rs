//! Typed error enum for `tp-index` store, source, search, results, probes, and
//! semantic preparation.

mod inspect;

use tp_kernel::{
    coded_error::{CodeDetail, CodedError, CodedFailure, ErrorCode, coded_error_in},
    kernel_error::KernelError,
};
use tp_runtime::{query_deadline::QueryDeadline, runtime_error::RuntimeError};

/// Typed failure returned by `tp-index` operations.
#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error(transparent)]
    Coded(#[from] CodedError),
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    #[cfg(feature = "semantic")]
    #[error(transparent)]
    Semantic(Box<tp_semantic::SemanticError>),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Sqlite(Box<rusqlite::Error>),
    #[error(transparent)]
    FromSql(Box<rusqlite::types::FromSqlError>),
    #[error(transparent)]
    Regex(Box<regex::Error>),
    #[error(transparent)]
    Ignore(Box<ignore::Error>),
    #[error(transparent)]
    Xml(Box<quick_xml::Error>),
    #[error(transparent)]
    Utf8(#[from] std::str::Utf8Error),
    #[error(transparent)]
    FromUtf8(Box<std::string::FromUtf8Error>),
    #[error(transparent)]
    ParseInt(#[from] std::num::ParseIntError),
    #[error(transparent)]
    TryFromInt(#[from] std::num::TryFromIntError),
    #[error(transparent)]
    StripPrefix(#[from] std::path::StripPrefixError),
    #[error("{message}")]
    Context {
        message: Box<str>,
        #[source]
        source: Box<Self>,
    },
    /// Stored facts that fail their checks; the file must be extracted again.
    #[error(transparent)]
    Facts(#[from] crate::store::facts::FactsError),
    #[error(
        "stored contents of {file} are damaged and the file on disk does not match them; run `trufflepig index` to repair the index"
    )]
    DamagedContents { file: Box<str> },
    #[error("{0}")]
    Message(Box<str>),
}

const _: () = assert!(size_of::<IndexError>() <= 40);

pub type Result<T> = std::result::Result<T, IndexError>;

macro_rules! impl_from_boxed {
    ($($from:ty => $variant:ident),+ $(,)?) => {
        $(
            impl From<$from> for IndexError {
                fn from(value: $from) -> Self {
                    Self::$variant(Box::new(value))
                }
            }
        )+
    };
}

impl_from_boxed!(
    rusqlite::Error => Sqlite,
    rusqlite::types::FromSqlError => FromSql,
    regex::Error => Regex,
    ignore::Error => Ignore,
    quick_xml::Error => Xml,
    std::string::FromUtf8Error => FromUtf8,
);

#[cfg(feature = "semantic")]
impl_from_boxed!(tp_semantic::SemanticError => Semantic);

impl From<quick_xml::events::attributes::AttrError> for IndexError {
    fn from(value: quick_xml::events::attributes::AttrError) -> Self {
        Self::Xml(Box::new(quick_xml::Error::InvalidAttr(value)))
    }
}

impl IndexError {
    pub fn msg(message: impl Into<Box<str>>) -> Self {
        Self::Message(message.into())
    }

    pub fn context(self, message: impl Into<Box<str>>) -> Self {
        Self::Context {
            message: message.into(),
            source: Box::new(self),
        }
    }

    pub(crate) fn ensure(condition: bool, message: &'static str) -> Result<()> {
        if condition {
            Ok(())
        } else {
            Err(Self::msg(message))
        }
    }

    /// Relabels a SQLite progress-handler interrupt as `timed_out:`.
    pub fn classify_deadline(self, _deadline: &QueryDeadline) -> Self {
        if self.is_sqlite_interrupted() {
            self.wrap_coded(|| coded!(TimedOut, "query deadline expired"))
                .into()
        } else {
            self
        }
    }
}

impl CodedFailure for IndexError {
    fn coded_error(&self) -> Option<&CodedError> {
        match self {
            Self::Coded(coded) => Some(coded),
            Self::Kernel(kernel) => kernel.coded_error(),
            Self::Runtime(runtime) => runtime.coded_error(),
            #[cfg(feature = "semantic")]
            Self::Semantic(semantic) => semantic.coded_error(),
            Self::Context { source, .. } => source.coded_error(),
            _ => std::error::Error::source(self).and_then(coded_error_in),
        }
    }

    fn has_code_anywhere(&self, code: ErrorCode) -> bool {
        self.has_coded_query(inspect::CodedQuery::Code(code))
    }

    fn has_detail_anywhere(&self, detail: CodeDetail) -> bool {
        self.has_coded_query(inspect::CodedQuery::Detail(detail))
    }

    fn into_error_source(self) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        match self {
            Self::Coded(coded) => Box::new(coded),
            Self::Kernel(kernel) => kernel.into_error_source(),
            Self::Runtime(runtime) => runtime.into_error_source(),
            #[cfg(feature = "semantic")]
            Self::Semantic(semantic) => semantic.into_error_source(),
            Self::Sqlite(sqlite) => sqlite,
            Self::Io(io) => Box::new(io),
            Self::ParseInt(parse) => Box::new(parse),
            other => Box::new(other),
        }
    }
}

/// Ergonomic `.context(...)` / `.with_context(...)` returning [`Result`].
pub(crate) trait IndexContext<T> {
    fn context(self, message: &'static str) -> Result<T>;
    fn with_context(self, f: impl FnOnce() -> String) -> Result<T>;
}

impl<T, E: Into<IndexError>> IndexContext<T> for std::result::Result<T, E> {
    fn context(self, message: &'static str) -> Result<T> {
        self.map_err(|error| error.into().context(message))
    }

    fn with_context(self, f: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|error| error.into().context(f()))
    }
}

impl<T> IndexContext<T> for Option<T> {
    fn context(self, message: &'static str) -> Result<T> {
        self.ok_or_else(|| IndexError::msg(message))
    }

    fn with_context(self, f: impl FnOnce() -> String) -> Result<T> {
        self.ok_or_else(|| IndexError::msg(f()))
    }
}

#[cfg(test)]
mod tests;
