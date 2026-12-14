use super::*;
use std::io::ErrorKind;
use tp_kernel::coded_error::format_chain;

#[test]
fn coded_failure_delegates_and_unwraps_wrapper_variants() {
    let wrapped = IndexError::from(
        coded!(IndexCacheUnavailable, "inner").with_detail(CodeDetail::SelectedCacheRefusal),
    )
    .context("outer");
    assert_eq!(wrapped.error_code(), Some(ErrorCode::IndexCacheUnavailable));
    assert!(wrapped.has_code_anywhere(ErrorCode::IndexCacheUnavailable));
    assert!(wrapped.has_detail_anywhere(CodeDetail::SelectedCacheRefusal));

    let runtime = IndexError::from(RuntimeError::from(coded!(TimedOut, "expired")));
    assert_eq!(runtime.error_code(), Some(ErrorCode::TimedOut));
    assert!(
        runtime
            .into_error_source()
            .downcast_ref::<CodedError>()
            .is_some()
    );

    let kernel = IndexError::from(KernelError::from(coded!(Usage, "bad")));
    assert_eq!(kernel.error_code(), Some(ErrorCode::Usage));
    assert!(
        kernel
            .into_error_source()
            .downcast_ref::<CodedError>()
            .is_some()
    );
}

#[test]
fn sqlite_interrupt_classification_preserves_chain() {
    let deadline = QueryDeadline::start();
    let interrupt = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
        None,
    );
    let error = IndexError::from(interrupt).context("read snapshot");
    assert!(error.is_sqlite_interrupted());

    let classified = error.classify_deadline(&deadline);
    assert!(ErrorCode::TimedOut.matches(&classified));
    assert!(format_chain(&classified).contains("read snapshot"));

    let other = IndexError::from(coded!(StaleSource, "changed"));
    assert!(!other.is_sqlite_interrupted());
    assert!(ErrorCode::StaleSource.matches(&other.classify_deadline(&deadline)));
}

#[test]
fn io_and_sqlite_inspectors_walk_context_wrappers() {
    let io =
        IndexError::from(std::io::Error::new(ErrorKind::NotFound, "missing")).context("read file");
    assert!(io.has_io_error_kind(|kind| kind == ErrorKind::NotFound));
    assert!(io.has_io_error(|err| err.kind() == ErrorKind::NotFound));
    assert!(!io.has_io_error_kind(|kind| kind == ErrorKind::PermissionDenied));

    let cannot_open = IndexError::from(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
        None,
    ))
    .context("open index");
    assert!(cannot_open.is_sqlite_cannot_open());
    assert!(!cannot_open.is_sqlite_corrupt());

    let corrupt = IndexError::from(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
        None,
    ))
    .context("check index");
    assert!(corrupt.is_sqlite_corrupt());
    assert!(!corrupt.is_sqlite_cannot_open());
}

#[test]
fn index_error_size_is_within_budget() {
    assert_eq!(size_of::<IndexError>(), 32);
}

#[cfg(feature = "semantic")]
#[test]
fn semantic_error_delegates_coded_and_io_checks() {
    let semantic = IndexError::from(tp_semantic::SemanticError::from(
        coded!(TimedOut, "embed timed out").with_detail(CodeDetail::LocalSpoolTimeout),
    ))
    .context("semantic lane");
    assert_eq!(semantic.error_code(), Some(ErrorCode::TimedOut));
    assert!(semantic.has_code_anywhere(ErrorCode::TimedOut));
    assert!(semantic.has_detail_anywhere(CodeDetail::LocalSpoolTimeout));

    let io_semantic = IndexError::from(tp_semantic::SemanticError::from(std::io::Error::new(
        ErrorKind::NotFound,
        "missing model",
    )))
    .context("load model");
    assert!(io_semantic.has_io_error_kind(|kind| kind == ErrorKind::NotFound));
}
