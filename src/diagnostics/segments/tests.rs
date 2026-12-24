use super::*;
use crate::diagnostics::{DiagnosticStore, DiagnosticsMode, tests::event};
use std::time::{Duration, SystemTime};

/// A journal with one request in each of `closed` closed segments and in the open one.
fn journal(cache: &Path, closed: usize) -> DiagnosticStore {
    let log = DiagnosticStore::open(cache, DiagnosticsMode::Metadata).unwrap();
    let mut recorded = event();
    recorded.context.request_id = "request-open".into();
    log.record(&recorded).unwrap();
    let line = fs::read_to_string(&list(&log.directory).unwrap()[0]).unwrap();
    for index in 0..closed {
        let started = super::super::records::now() - 100 + index as u64;
        let path = log
            .directory
            .join(format!("events-{started:020}-closed.jsonl"));
        fs::write(
            path,
            line.replace("request-open", &format!("request-{index}")),
        )
        .unwrap();
    }
    log
}

fn names(directory: &Path, suffix: &str) -> usize {
    files(directory)
        .unwrap()
        .iter()
        .filter(|path| path.to_str().unwrap().ends_with(suffix))
        .count()
}

#[test]
fn compressed_segments_stay_in_every_audit() {
    let cache = tp_test_support::scratch_dir();
    let log = journal(cache.path(), 2);
    let before = log.audit(None).unwrap();
    assert_eq!(before.retained_requests, 3, "{before:?}");
    assert_eq!(compress_closed(&log.directory).unwrap(), 2);
    assert_eq!(names(&log.directory, COMPRESSED), 2);
    assert_eq!(names(&log.directory, OPEN), 1, "the open segment stays");
    let after = log.audit(None).unwrap();
    assert_eq!(after.retained_requests, before.retained_requests);
    assert_eq!(after.malformed_records, 0);
    assert_eq!(compress_closed(&log.directory).unwrap(), 0);
}

#[test]
fn forgetting_logs_removes_compressed_and_unfinished_segments() {
    let cache = tp_test_support::scratch_dir();
    let log = journal(cache.path(), 2);
    compress_closed(&log.directory).unwrap();
    fs::write(log.directory.join("events-1-a.jsonl.zst.partial"), b"half").unwrap();
    log.forget().unwrap();
    assert_eq!(files(&log.directory).unwrap(), Vec::<PathBuf>::new());
    assert_eq!(log.audit(None).unwrap().retained_requests, 0);
}

#[test]
fn a_segment_forgotten_during_compression_leaves_no_copy() {
    let cache = tp_test_support::scratch_dir();
    let log = journal(cache.path(), 1);
    let segment = list(&log.directory).unwrap().remove(0);
    let held = lock_directory(&log.directory).unwrap().unwrap();
    // A busy directory postpones the swap and keeps the source.
    assert!(!compress(&log.directory, &segment).unwrap());
    assert!(segment.is_file());
    fs2::FileExt::unlock(&held).unwrap();
    log.forget().unwrap();
    assert!(compress(&log.directory, &segment).unwrap());
    assert_eq!(files(&log.directory).unwrap(), Vec::<PathBuf>::new());
}

#[test]
fn an_interrupted_swap_counts_requests_once_and_is_finished_later() {
    let cache = tp_test_support::scratch_dir();
    let log = journal(cache.path(), 1);
    let source = list(&log.directory).unwrap().remove(0);
    let bytes = fs::read(&source).unwrap();
    compress_closed(&log.directory).unwrap();
    fs::write(&source, bytes).unwrap();
    assert_eq!(list(&log.directory).unwrap().len(), 2);
    assert_eq!(log.audit(None).unwrap().retained_requests, 2);
    compress_closed(&log.directory).unwrap();
    assert!(!source.exists());
}

#[test]
fn a_damaged_segment_counts_as_malformed_and_hides_no_other() {
    let cache = tp_test_support::scratch_dir();
    let log = journal(cache.path(), 2);
    compress_closed(&log.directory).unwrap();
    let first = list(&log.directory).unwrap().remove(0);
    fs::write(first, b"not a zstd frame").unwrap();
    let report = log.audit(None).unwrap();
    assert_eq!((report.retained_requests, report.malformed_records), (2, 1));
    assert!(report.incomplete_window);
}

#[test]
fn a_full_last_segment_is_closed_and_keeps_its_time() {
    let cache = tp_test_support::scratch_dir();
    let log = DiagnosticStore::open(cache.path(), DiagnosticsMode::Metadata).unwrap();
    let now = super::super::records::now();
    let full = log.directory.join(format!("events-{now:020}-full.jsonl"));
    let old = SystemTime::now() - Duration::from_secs(86_400);
    let file = File::create(&full).unwrap();
    file.set_len(SEGMENT_BYTES).unwrap();
    file.set_modified(old).unwrap();
    assert_eq!(compress_closed(&log.directory).unwrap(), 1);
    let copy = compressed(&full).metadata().unwrap();
    assert!(copy.len() < 64 * 1024);
    assert!(copy.modified().unwrap() <= old + Duration::from_secs(1));
    // The next record opens a new segment instead of extending the copy.
    log.record(&event()).unwrap();
    assert_eq!(list(&log.directory).unwrap().len(), 2);
}
