use super::{ScanPoll, ScanStop, live_regex, live_regex_polled};
use crate::{
    index_error::Result,
    results::Hit,
    search::{Query, tests::fixture},
    store::Store,
};
use serde_json::Value;
use std::{
    os::unix::net::UnixStream,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tp_runtime::query_deadline::QueryDeadline;

mod match_lines;
mod reading_order;

struct Scanned {
    hits: Vec<Hit>,
    coverage: Value,
    truncated: bool,
}

impl Scanned {
    fn lines(&self) -> Vec<String> {
        self.hits
            .iter()
            .map(|hit| format!("{}:{}", hit.path, hit.start_line))
            .collect()
    }
}

fn scan(store: &Store, query: &str, poll: &ScanPoll<'_>) -> Result<Scanned> {
    let query = Query::parse(query)?;
    let paths = query.path.bind(&store.conn)?;
    let mut scanned = Scanned {
        hits: Vec::new(),
        coverage: serde_json::json!({}),
        truncated: false,
    };
    live_regex_polled(
        store,
        &query,
        &paths,
        store.results_cache(),
        &mut scanned.hits,
        &mut scanned.coverage,
        &mut scanned.truncated,
        poll,
    )?;
    Ok(scanned)
}

fn complete(store: &Store, query: &str) -> Scanned {
    scan(store, query, &|_| None).unwrap()
}

/// One fixture file.
struct SourceFile {
    path: String,
    text: String,
}

impl SourceFile {
    fn new(path: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            text: text.into(),
        }
    }
}

fn numbered(count: usize, text: &str) -> Vec<SourceFile> {
    (0..count)
        .map(|index| SourceFile::new(format!("src/f{index:04}.rs"), text))
        .collect()
}

struct IndexedFiles {
    root: tempfile::TempDir,
    cache: tempfile::TempDir,
    store: Store,
}

fn indexed(files: &[SourceFile]) -> IndexedFiles {
    let files: Vec<_> = files
        .iter()
        .map(|file| (file.path.as_str(), file.text.as_bytes()))
        .collect();
    let (root, cache, store) = fixture(&files);
    IndexedFiles { root, cache, store }
}

#[test]
fn a_deadline_keeps_the_hits_already_found_and_counts_unread_files() {
    let project = indexed(&numbered(200, "needle\n"));
    let store = &project.store;
    let reads = AtomicUsize::new(0);
    let found = scan(store, "re:needle", &|file| {
        (file.is_some() && reads.fetch_add(1, Ordering::Relaxed) >= 40)
            .then_some(ScanStop::Deadline)
    })
    .unwrap();
    assert_eq!(found.hits.len(), 40);
    assert!(found.truncated);
    assert_eq!(found.coverage["live_checked_files"], 40);
    assert_eq!(found.coverage["live_unscanned_files"], 160);
    assert_eq!(found.coverage["live_scan"]["status"], "incomplete");
    assert_eq!(found.coverage["live_scan"]["reason"], "deadline");
    assert_eq!(found.coverage["live_scan"]["listed_every_file"], true);
}

#[test]
fn a_deadline_while_listing_reports_unknown_files_as_unread() {
    let project = indexed(&numbered(3, "needle\n"));
    let store = &project.store;
    let found = scan(store, "re:needle", &|_| Some(ScanStop::Deadline)).unwrap();
    assert!(found.hits.is_empty() && found.truncated);
    assert_eq!(found.coverage["live_unscanned_files"], 1);
    assert_eq!(found.coverage["live_scan"]["listed_every_file"], false);
}

#[test]
fn an_interrupted_listing_counts_candidates_without_starting_reads() {
    let batch = super::candidate_files::WALK_POLL_ENTRIES;
    let project = indexed(&numbered(batch, "needle\n"));
    let polls = AtomicUsize::new(0);
    let found = scan(&project.store, "re:needle", &|file| {
        assert!(file.is_none(), "reading started after listing stopped");
        (polls.fetch_add(1, Ordering::Relaxed) == 1).then_some(ScanStop::Deadline)
    })
    .unwrap();
    assert!(found.hits.is_empty() && found.truncated);
    assert_eq!(found.coverage["live_checked_files"], 0);
    assert_eq!(found.coverage["live_scan"]["listed_every_file"], false);
    // The first batch includes the root directory, src/ and the rest are files.
    assert_eq!(found.coverage["live_unscanned_files"], batch - 2);
}

#[test]
fn a_deadline_inside_one_file_keeps_its_earlier_lines() {
    let (_root, _cache, store) = fixture(&[("many.rs", "needle\n".repeat(128).as_bytes())]);
    let polls = AtomicUsize::new(0);
    // Polls: the listing, the file, then every 64th match.
    let found = scan(&store, "re:needle", &|_| {
        (polls.fetch_add(1, Ordering::Relaxed) == 2).then_some(ScanStop::Deadline)
    })
    .unwrap();
    assert_eq!(found.hits.len(), 63);
    assert_eq!(found.coverage["live_checked_files"], 0);
    assert_eq!(found.coverage["live_unscanned_files"], 1);
}

#[test]
fn cancellation_and_spent_deadlines_fail_instead_of_returning_a_page() {
    let (_root, cache, store) = fixture(&[("lib.rs", b"needle\n")]);
    let error = scan(&store, "re:needle", &|file| {
        file.map(|_| ScanStop::Cancelled)
    })
    .err()
    .unwrap();
    assert!(error.to_string().starts_with("timed_out:"), "{error}");

    let (client, server) = UnixStream::pair().unwrap();
    drop(client);
    // An invalid pattern shows that a spent request is refused before compiling.
    for (pattern, deadline) in [
        ("re:(", QueryDeadline::after(Duration::ZERO)),
        (
            "re:needle",
            QueryDeadline::start().with_peer(Arc::new(server)),
        ),
    ] {
        let query = Query::parse(pattern).unwrap();
        let error = live_regex(
            &store,
            &query,
            &query.path.bind(&store.conn).unwrap(),
            cache.path(),
            &mut Vec::new(),
            &mut serde_json::json!({}),
            &mut false,
            &deadline,
        )
        .unwrap_err();
        assert!(error.to_string().starts_with("timed_out:"), "{error}");
    }
}

#[test]
fn a_complete_scan_reports_no_unread_files() {
    let (_root, cache, store) = fixture(&[("lib.rs", b"needle\n"), ("blob.bin", b"needle\0")]);
    let query = Query::parse("re:needle").unwrap();
    let found = crate::search::search(&store, &query, false, cache.path()).unwrap();
    assert_eq!(found.hits.len(), 1);
    assert!(!found.truncated);
    assert_eq!(found.coverage["live_read_failures"], 0);
    assert_eq!(found.coverage["live_excluded_files"], 1);
    assert!(found.coverage.get("live_unscanned_files").is_none());
}
