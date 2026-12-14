//! Source-chain traversal and [`CodedFailure`] implementation for
//! [`BoardTransportError`].

use super::BoardTransportError;
use tp_board_domain::board_domain_error::BoardDomainError;
use tp_board_store::board_store_error::BoardStoreError;
use tp_kernel::{
    coded_error::{CodeDetail, CodedError, CodedFailure, ErrorCode, RelayedError, coded_error_in},
    kernel_error::KernelError,
};
use tp_runtime::runtime_error::RuntimeError;

pub(super) fn downcast_boxed<'a, T: std::error::Error + 'static>(
    cause: &'a (dyn std::error::Error + 'static),
) -> Option<&'a T> {
    cause
        .downcast_ref::<T>()
        .or_else(|| cause.downcast_ref::<Box<T>>().map(Box::as_ref))
}

pub(super) fn find_in_source<'a, T>(
    mut current: Option<&'a (dyn std::error::Error + 'static)>,
    mut predicate: impl FnMut(&'a (dyn std::error::Error + 'static)) -> Option<T>,
) -> Option<T> {
    while let Some(cause) = current {
        if let Some(found) = predicate(cause) {
            return Some(found);
        }
        current = cause.source();
    }
    None
}

pub(super) fn any_source(
    error: &(dyn std::error::Error + 'static),
    mut predicate: impl FnMut(&(dyn std::error::Error + 'static)) -> bool,
) -> bool {
    find_in_source(error.source(), |cause| predicate(cause).then_some(())).is_some()
}

#[derive(Clone, Copy)]
enum ChainQuery {
    Code(ErrorCode),
    Detail(CodeDetail),
}

impl ChainQuery {
    fn matches_coded(self, coded: &CodedError) -> bool {
        match self {
            Self::Code(code) => coded.code() == code,
            Self::Detail(detail) => coded.detail() == Some(detail),
        }
    }

    fn matches_failure<E: CodedFailure>(self, failure: &E) -> bool {
        match self {
            Self::Code(code) => failure.has_code_anywhere(code),
            Self::Detail(detail) => failure.has_detail_anywhere(detail),
        }
    }
}

impl BoardTransportError {
    fn has_anywhere(&self, query: ChainQuery) -> bool {
        if self.coded_error().is_some_and(|c| query.matches_coded(c)) {
            return true;
        }
        match self {
            Self::Context { source, .. } => source.has_anywhere(query),
            Self::Relayed(relayed) => query.matches_failure(relayed),
            Self::Store(store) => query.matches_failure(store),
            Self::Domain(domain) => query.matches_failure(domain),
            Self::Runtime(runtime) => query.matches_failure(runtime),
            Self::Kernel(kernel) => query.matches_failure(kernel),
            _ => any_source(self, |cause| {
                downcast_boxed::<CodedError>(cause).is_some_and(|c| query.matches_coded(c))
                    || downcast_boxed::<Self>(cause).is_some_and(|e| e.has_anywhere(query))
                    || downcast_boxed::<RelayedError>(cause)
                        .is_some_and(|e| query.matches_failure(e))
                    || downcast_boxed::<BoardStoreError>(cause)
                        .is_some_and(|e| query.matches_failure(e))
                    || downcast_boxed::<BoardDomainError>(cause)
                        .is_some_and(|e| query.matches_failure(e))
                    || downcast_boxed::<RuntimeError>(cause)
                        .is_some_and(|e| query.matches_failure(e))
                    || downcast_boxed::<KernelError>(cause)
                        .is_some_and(|e| query.matches_failure(e))
            }),
        }
    }
}

impl CodedFailure for BoardTransportError {
    fn coded_error(&self) -> Option<&CodedError> {
        match self {
            Self::Coded(coded) => Some(coded),
            Self::Relayed(relayed) => relayed.coded_error(),
            Self::Kernel(kernel) => kernel.coded_error(),
            Self::Runtime(runtime) => runtime.coded_error(),
            Self::Domain(domain) => domain.coded_error(),
            Self::Store(store) => store.coded_error(),
            Self::Context { source, .. } => source.coded_error(),
            _ => std::error::Error::source(self).and_then(coded_error_in),
        }
    }

    fn has_code_anywhere(&self, code: ErrorCode) -> bool {
        self.has_anywhere(ChainQuery::Code(code))
    }

    fn has_detail_anywhere(&self, detail: CodeDetail) -> bool {
        self.has_anywhere(ChainQuery::Detail(detail))
    }

    fn into_error_source(self) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        match self {
            Self::Coded(coded) => Box::new(coded),
            Self::Relayed(relayed) => relayed.into_error_source(),
            Self::Kernel(kernel) => kernel.into_error_source(),
            Self::Runtime(runtime) => runtime.into_error_source(),
            Self::Domain(domain) => domain.into_error_source(),
            Self::Store(store) => store.into_error_source(),
            Self::Board(board) => board,
            Self::PreflightTimeout(preflight) => preflight,
            Self::AmbiguousWriteTimeout(ambiguous) => ambiguous,
            Self::AdmissionBusy(advice) => advice,
            Self::Io(io) => Box::new(io),
            other => Box::new(other),
        }
    }
}
