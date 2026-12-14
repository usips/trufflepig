//! Typed error codes behind the `code: message` text agents parse.
//! Producers raise a [`CodedError`] built by [`crate::coded!`] or attach one with
//! [`CodedContext`]; control flow matches [`CodedFailure`], never rendered text.
//! Text that crosses a process boundary is parsed once by
//! [`CodedError::from_relayed`]. Contract: `docs/diagnostics-contract.md#error-codes`.
mod coded_failure;
mod error_code_inventory;

pub use coded_failure::{
    CodedContext, CodedFailure, CodedFailureContext, ErrorChain, coded_error_in, format_chain,
};
pub use error_code_inventory::ErrorCode;
pub use relayed_codes::{
    RelayedError, UncodedRelayedText, codes_in_text, named_codes_in_failure, relayed_error,
};
use std::fmt;

/// Builds a [`CodedError`] from a code variant and `format!` arguments:
/// `coded!(StaleSource, "{path} changed")` renders `stale_source: PATH changed`.
#[macro_export]
macro_rules! coded {
    ($code:ident, $($message:tt)+) => {
        $crate::coded_error::CodedError::new(
            $crate::coded_error::ErrorCode::$code,
            ::std::fmt::format(::std::format_args!($($message)+)),
        )
    };
}

impl ErrorCode {
    /// Reads the code that leads relayed text, after any `daemon:` relay
    /// wrappers, with the detail that follows it.
    #[doc(hidden)]
    pub fn leading(text: &str) -> Option<(Self, &str)> {
        leading_with_wrappers(text).map(|(code, detail, _)| (code, detail))
    }

    /// Whether `error`'s outermost code is this one.
    pub fn matches<E: CodedFailure + ?Sized>(self, error: &E) -> bool {
        error.has_code(self)
    }

    /// Whether any coded layer of `error`'s chain carries this code.
    pub fn is_anywhere_in_failure<E: CodedFailure + ?Sized>(self, error: &E) -> bool {
        error.has_code_anywhere(self)
    }
}

/// The leading code, its detail, and whether `daemon:` wrappers preceded it.
fn leading_with_wrappers(text: &str) -> Option<(ErrorCode, &str, bool)> {
    const RELAY_LABEL: &str = "daemon";
    let mut rest = text;
    let mut wrapped = false;
    loop {
        rest = rest.trim_start();
        if rest.trim_end() == ErrorCode::DatabaseLocked.as_str() {
            return Some((ErrorCode::DatabaseLocked, "", wrapped));
        }
        let (label, detail) = rest.split_once(':')?;
        if label == RELAY_LABEL {
            rest = detail;
            wrapped = true;
            continue;
        }
        return ErrorCode::parse(label).map(|code| (code, detail.trim_start(), wrapped));
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A finer distinction under one code that local matchers need. It never
/// renders and does not survive a process boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodeDetail {
    /// `source_unavailable`: a contained path component is missing or unsafe.
    PathMissingOrUnsafe,
    /// `source_unavailable`: the contained path is not a regular file.
    NotRegularFile,
    /// `index_cache_unavailable`: the selected cache itself refused access.
    SelectedCacheRefusal,
    /// `timed_out`: a file-spool wait expired locally, not in the daemon.
    LocalSpoolTimeout,
    /// `timed_out`: the deadline expired while rechecking current source.
    CurrentSourceRecheck,
}

impl CodeDetail {
    /// Whether any coded layer of `error`'s chain carries this detail.
    pub fn is_anywhere_in_failure<E: CodedFailure + ?Sized>(self, error: &E) -> bool {
        error.has_detail_anywhere(self)
    }
}

#[derive(Debug)]
struct CodedErrorInner {
    code: ErrorCode,
    text: Box<str>,
    message_start: u32,
    relay_wrapped: bool,
    /// Parsed from text that crossed a process boundary.
    relayed: bool,
    detail: Option<CodeDetail>,
    source: Option<Box<dyn std::error::Error + Send + Sync + 'static>>,
}

/// An error with a stable code, boxed to 8 bytes with a free `Option` niche.
/// Its optional source continues the cause chain formatted by [`ErrorChain`].
#[derive(Debug)]
pub struct CodedError(Box<CodedErrorInner>);

const _: () = assert!(size_of::<CodedError>() == 8);
const _: () = assert!(size_of::<Option<CodedError>>() == 8);

impl CodedError {
    /// Renders `code: message`.
    pub fn new(code: ErrorCode, message: impl AsRef<str>) -> Self {
        let message = message.as_ref();
        let prefix = code.as_str().len() + 2;
        let mut text = String::with_capacity(prefix + message.len());
        text.push_str(code.as_str());
        text.push_str(": ");
        text.push_str(message);
        Self(Box::new(CodedErrorInner {
            code,
            text: text.into_boxed_str(),
            message_start: u32::try_from(prefix).unwrap_or(u32::MAX),
            relay_wrapped: false,
            relayed: false,
            detail: None,
            source: None,
        }))
    }

    pub fn with_detail(mut self, detail: CodeDetail) -> Self {
        self.0.detail = Some(detail);
        self
    }

    /// Makes `source` the next error in the chain.
    pub fn caused_by(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.0.source = Some(Box::new(source));
        self
    }

    /// Makes a boxed error the next error in the chain.
    pub fn caused_by_boxed(
        mut self,
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    ) -> Self {
        self.0.source = Some(source);
        self
    }

    /// Makes a typed [`CodedFailure`] the next error in the chain, unwrapping
    /// wrapper enums so inner [`CodedError`] layers stay visible to chain walks.
    pub fn caused_by_failure(self, source: impl CodedFailure + Send + Sync + 'static) -> Self {
        self.caused_by_boxed(source.into_error_source())
    }

    /// Keeps relayed `text` verbatim when [`ErrorCode::leading`] finds its code;
    /// codes later in the text stay discoverable through [`codes_in_text`].
    pub fn from_relayed(text: String) -> Result<Self, String> {
        let Some((code, detail, relay_wrapped)) = leading_with_wrappers(&text) else {
            return Err(text);
        };
        let message_start = text.len() - detail.len();
        Ok(Self(Box::new(CodedErrorInner {
            code,
            text: text.into_boxed_str(),
            message_start: u32::try_from(message_start).unwrap_or(u32::MAX),
            relay_wrapped,
            relayed: true,
            detail: None,
            source: None,
        })))
    }

    /// Prefixes one `daemon: ` relay wrapper, keeping the code.
    pub fn relayed_by_daemon(mut self) -> Self {
        const RELAY_PREFIX: &str = "daemon: ";
        let mut text = String::with_capacity(RELAY_PREFIX.len() + self.0.text.len());
        text.push_str(RELAY_PREFIX);
        text.push_str(&self.0.text);
        self.0.text = text.into_boxed_str();
        self.0.message_start = self
            .0
            .message_start
            .saturating_add(RELAY_PREFIX.len() as u32);
        self.0.relay_wrapped = true;
        self
    }

    pub fn code(&self) -> ErrorCode {
        self.0.code
    }

    /// Whether `daemon:` relay wrappers precede the code.
    pub fn is_relay_wrapped(&self) -> bool {
        self.0.relay_wrapped
    }

    /// Whether this error was parsed from relayed text.
    pub fn is_relayed(&self) -> bool {
        self.0.relayed
    }

    pub fn detail(&self) -> Option<CodeDetail> {
        self.0.detail
    }

    /// A sourceless copy whose text gains `suffix`, keeping the code and detail.
    pub fn appended(&self, suffix: &str) -> Self {
        let mut text = String::with_capacity(self.0.text.len() + suffix.len());
        text.push_str(&self.0.text);
        text.push_str(suffix);
        Self(Box::new(CodedErrorInner {
            code: self.0.code,
            text: text.into_boxed_str(),
            message_start: self.0.message_start,
            relay_wrapped: self.0.relay_wrapped,
            relayed: self.0.relayed,
            detail: self.0.detail,
            source: None,
        }))
    }

    /// The text after the leading code.
    pub fn message(&self) -> &str {
        self.0
            .text
            .get(self.0.message_start as usize..)
            .unwrap_or("")
    }
}

impl fmt::Display for CodedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0.text)
    }
}

impl std::error::Error for CodedError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0
            .source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

// Declared after `coded!` so its tests can raise coded errors.
mod relayed_codes;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod text_match_guard;
