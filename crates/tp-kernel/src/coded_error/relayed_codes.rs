//! Codes named inside text relayed across a process boundary. A relayed
//! reply keeps only its leading code as the typed code; codes spelled later
//! in the text stay discoverable for outcome classification through
//! [`codes_in_text`], never for control flow, which matches [`CodedFailure`].
use super::{CodedError, CodedFailure, ErrorCode};
use std::fmt;

/// Relayed failure text that leads with no registered code, kept verbatim.
#[derive(Debug)]
pub struct UncodedRelayedText {
    text: Box<str>,
}

const _: () = assert!(size_of::<UncodedRelayedText>() == 16);

impl UncodedRelayedText {
    pub fn new(text: impl Into<Box<str>>) -> Self {
        Self { text: text.into() }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl fmt::Display for UncodedRelayedText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

impl std::error::Error for UncodedRelayedText {}

/// Typed error parsed once from failure text that crossed a process boundary.
#[derive(Debug, thiserror::Error)]
pub enum RelayedError {
    #[error(transparent)]
    Coded(#[from] CodedError),
    #[error(transparent)]
    Uncoded(#[from] UncodedRelayedText),
}

const _: () = assert!(size_of::<RelayedError>() <= 24);

impl CodedFailure for RelayedError {
    fn coded_error(&self) -> Option<&CodedError> {
        match self {
            Self::Coded(coded) => Some(coded),
            Self::Uncoded(_) => None,
        }
    }

    fn into_error_source(self) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        match self {
            Self::Coded(coded) => Box::new(coded),
            Self::Uncoded(uncoded) => Box::new(uncoded),
        }
    }
}

/// Types relayed failure text: a [`CodedError`] when a registered code leads
/// it, otherwise [`UncodedRelayedText`].
pub fn relayed_error(text: String) -> RelayedError {
    CodedError::from_relayed(text).map_or_else(
        |text| RelayedError::Uncoded(UncodedRelayedText::new(text)),
        RelayedError::Coded,
    )
}

/// Every code a [`CodedFailure`] names, outermost first: its coded layer's
/// code plus any codes spelled inside relayed text. For classification only.
pub fn named_codes_in_failure(error: &(impl CodedFailure + ?Sized)) -> Vec<ErrorCode> {
    let mut found = Vec::new();
    if let Some(coded) = error.coded_error() {
        found.push(coded.code());
        if coded.is_relayed() {
            found.extend(codes_in_text(coded.message()));
        }
    } else if let Some(uncoded) = error
        .source()
        .and_then(|s| s.downcast_ref::<UncodedRelayedText>())
    {
        found.extend(codes_in_text(uncoded.as_str()));
    }
    let mut current = error.source();
    while let Some(cause) = current {
        if let Some(coded) = cause.downcast_ref::<CodedError>() {
            found.push(coded.code());
            if coded.is_relayed() {
                found.extend(codes_in_text(coded.message()));
            }
        } else if let Some(uncoded) = cause.downcast_ref::<UncodedRelayedText>() {
            found.extend(codes_in_text(uncoded.as_str()));
        }
        current = cause.source();
    }
    found
}

/// Codes spelled as whole snake_case words of `text`. A code without an
/// underscore (`usage`) counts only in `code:` position, so plain English
/// words name nothing.
pub fn codes_in_text(text: &str) -> impl Iterator<Item = ErrorCode> + '_ {
    let word_byte = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_';
    let bytes = text.as_bytes();
    let mut position = 0;
    std::iter::from_fn(move || {
        while position < bytes.len() {
            while position < bytes.len() && !word_byte(bytes[position]) {
                position += 1;
            }
            let start = position;
            while position < bytes.len() && word_byte(bytes[position]) {
                position += 1;
            }
            let word = &text[start..position];
            let in_code_position = bytes.get(position) == Some(&b':');
            let preceded_by_word = start > 0 && bytes[start - 1].is_ascii_alphanumeric();
            if preceded_by_word || word.is_empty() {
                continue;
            }
            if let Some(code) = ErrorCode::parse(word)
                && (word.contains('_') || in_code_position)
            {
                return Some(code);
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(text: &str) -> Vec<ErrorCode> {
        codes_in_text(text).collect()
    }

    #[test]
    fn whole_code_words_count_and_english_usage_does_not() {
        assert_eq!(
            codes("waited 5 s; index_cache_unavailable (member) usage: x"),
            [ErrorCode::IndexCacheUnavailable, ErrorCode::Usage]
        );
        assert!(codes("see usage below; Resource temporarily unavailable").is_empty());
        assert!(codes("xstale_source and stale_sources and Stale_source").is_empty());
    }

    #[test]
    fn relayed_layers_expose_inner_codes_and_local_layers_do_not() {
        let relayed = relayed_error("daemon: timed_out: wait; index_cache_unavailable".into());
        assert_eq!(
            named_codes_in_failure(&relayed),
            [ErrorCode::TimedOut, ErrorCode::IndexCacheUnavailable]
        );
        assert_eq!(relayed.error_code(), Some(ErrorCode::TimedOut));
        assert!(!relayed.has_code_anywhere(ErrorCode::IndexCacheUnavailable));

        let uncoded = relayed_error("load page: budget_too_small: need 900".into());
        assert_eq!(uncoded.error_code(), None);
        if let RelayedError::Uncoded(ref inner) = uncoded {
            assert_eq!(codes(inner.as_str()), [ErrorCode::BudgetTooSmall]);
        } else {
            panic!("expected uncoded relayed text");
        }

        let local = coded!(TimedOut, "mentions index_cache_unavailable");
        assert_eq!(named_codes_in_failure(&local), [ErrorCode::TimedOut]);
    }
}
