//! Typed history resource-limit refusals. Their text renders unchanged, and
//! callers recognize them by type instead of by wording.
use crate::runtime_error::RuntimeError;
use std::{error::Error, fmt};
use tp_kernel::coded_error::{CodedError, ErrorCode};

/// A Git input, output, or object that exceeds a history resource limit.
#[derive(Debug)]
pub struct ResourceLimitExceeded(pub &'static str);

impl fmt::Display for ResourceLimitExceeded {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl Error for ResourceLimitExceeded {}

/// Whether `error`'s outermost layer is a resource-limit refusal.
pub fn is_resource_limited(error: &(dyn Error + 'static)) -> bool {
    error.is::<ResourceLimitExceeded>()
        || error
            .downcast_ref::<CodedError>()
            .is_some_and(|coded| coded.code() == ErrorCode::HistoryResourceLimited)
        || error
            .downcast_ref::<RuntimeError>()
            .is_some_and(RuntimeError::is_outermost_resource_limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_outermost_typed_limit_counts() {
        let limit = RuntimeError::from(ResourceLimitExceeded("Git output exceeds resource limit"));
        assert_eq!(limit.to_string(), "Git output exceeds resource limit");
        assert!(is_resource_limited(&limit));
        let staged = RuntimeError::from(coded!(
            HistoryResourceLimited,
            "serialized staging capacity reached"
        ));
        assert!(is_resource_limited(&staged));
        assert!(!is_resource_limited(
            &limit.context("historical blob unavailable")
        ));
        assert!(!is_resource_limited(&RuntimeError::msg(
            "mentions a resource limit"
        )));
    }
}
