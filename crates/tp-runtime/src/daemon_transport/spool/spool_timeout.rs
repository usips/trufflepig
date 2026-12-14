//! Provenance for a locally expired file-spool transport deadline.

use tp_kernel::coded_error::{CodeDetail, CodedError, CodedFailure, ErrorCode};

/// The `timed_out` answer for a spool wait whose deadline expired locally.
pub(super) fn local_spool_timeout() -> CodedError {
    coded!(TimedOut, "spooled request deadline expired").with_detail(CodeDetail::LocalSpoolTimeout)
}

pub fn is_local_spool_timeout(error: &(impl CodedFailure + ?Sized)) -> bool {
    CodeDetail::LocalSpoolTimeout.is_anywhere_in_failure(error)
}

/// Whether `error` is a `timed_out` answer or a locally expired spool wait.
pub fn is_spool_or_coded_timeout(error: &(impl CodedFailure + ?Sized)) -> bool {
    ErrorCode::TimedOut.matches(error) || is_local_spool_timeout(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_error::RuntimeError;

    #[test]
    fn local_spool_timeout_preserves_wire_text_and_provenance() {
        let directory = tp_test_support::scratch("st-");
        let context = tp_kernel::request_context::RequestContext::new(None, None);
        let error = super::super::request(
            directory.path(),
            &["status".into()],
            &context,
            crate::query_deadline::QueryDeadline::after(std::time::Duration::ZERO),
        )
        .unwrap_err();
        let text = error.to_string();
        assert_eq!(text, "timed_out: spooled request deadline expired");
        assert!(is_local_spool_timeout(
            &error.context("local spool attempt")
        ));
        assert!(!is_local_spool_timeout(&RuntimeError::msg(text)));
    }
}
