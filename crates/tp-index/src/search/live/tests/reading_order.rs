use super::{SourceFile, complete, indexed, numbered};
use crate::{
    results::MAX_HITS,
    search::{
        Query,
        live::{candidate_files::CandidateFiles, compile, files_matching},
        path_prior::PathPrior,
        tests::fixture,
    },
    store::Store,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use tp_runtime::query_deadline::QueryDeadline;

struct Listing {
    paths: Vec<String>,
    polls: usize,
}

fn listed(store: &Store, query: &str) -> Listing {
    let query = Query::parse(query).unwrap();
    let paths = query.path.bind(&store.conn).unwrap();
    let polls = AtomicUsize::new(0);
    let poll = |_: Option<&str>| {
        polls.fetch_add(1, Ordering::Relaxed);
        None
    };
    let prior = PathPrior::for_query(&query);
    let files =
        CandidateFiles::list(store, &query, &paths, store.results_cache(), &prior, &poll).unwrap();
    Listing {
        paths: files.paths,
        polls: polls.into_inner(),
    }
}

#[test]
fn declaring_lines_lead_then_sources_then_tests_then_docs() {
    let (_root, _cache, store) = fixture(&[
        ("AGENTS.md", b"TileIndex notes\n"),
        (
            "src/a_use.rs",
            b"use crate::TileIndex;\nfn go(index: TileIndex) {}\n",
        ),
        ("src/z_home.rs", b"// TileIndex\npub struct TileIndex;\n"),
        ("tests/first.rs", b"struct TileIndex;\n"),
    ]);
    let expected = [
        "src/z_home.rs:2",
        "src/a_use.rs:1",
        "src/a_use.rs:2",
        "src/z_home.rs:1",
        "tests/first.rs:1",
        "AGENTS.md:1",
    ];
    assert_eq!(complete(&store, "re:TileIndex").lines(), expected);
    // A query that names tests ranks them with the sources, declarations first.
    assert_eq!(
        complete(&store, "re:TileIndex file:tests/ file:src/a_use").lines()[0],
        "tests/first.rs:1"
    );
    // One file reads top to bottom.
    assert_eq!(
        complete(&store, "re:TileIndex file:src/z_home.rs").lines(),
        ["src/z_home.rs:1", "src/z_home.rs:2"]
    );
}

#[test]
fn a_capped_scan_returns_the_same_leading_files_every_time() {
    let mut files = numbered(MAX_HITS / 50 + 100, &"needle\n".repeat(50));
    files.push(SourceFile::new("docs/a.md", "needle\n"));
    let project = indexed(&files);
    let store = &project.store;
    let first = complete(store, "re:needle");
    assert_eq!(first.hits.len(), MAX_HITS);
    assert!(first.truncated);
    assert!(first.coverage.get("live_unscanned_files").is_none());
    let last = MAX_HITS / 50 - 1;
    assert_eq!(
        first.lines().last().unwrap(),
        &format!("src/f{last:04}.rs:50")
    );
    for _ in 0..3 {
        assert_eq!(complete(store, "re:needle").lines(), first.lines());
    }
}

#[test]
fn prefixes_prune_the_walk_without_changing_the_answer() {
    let mut files = numbered(600, "needle\n");
    files.push(SourceFile::new("web/app/x.ts", "needle\n"));
    files.push(SourceFile::new("web/other/y.ts", "needle\n"));
    files.push(SourceFile::new("web/app/deep/z.ts", "needle\n"));
    let project = indexed(&files);
    let store = &project.store;
    let Listing { paths, polls } = listed(store, "re:needle file:web/app/");
    assert_eq!(paths, ["web/app/deep/z.ts", "web/app/x.ts"]);
    // 600 files under src/ would need more than one listing poll.
    assert_eq!(polls, 1);
    assert_eq!(listed(store, "re:needle -file:src/").polls, 1);
    // A value that is no root prefix still finds components anywhere.
    assert_eq!(
        listed(store, "re:needle file:deep/").paths,
        ["web/app/deep/z.ts"]
    );
    // Ignore rules above the prefix still apply.
    std::fs::write(project.root.path().join(".gitignore"), "web/app/deep/\n").unwrap();
    assert_eq!(
        listed(store, "re:needle file:web/app/").paths,
        ["web/app/x.ts"]
    );
}

#[test]
fn a_cache_inside_the_checkout_is_excluded_without_hiding_its_siblings() {
    let (root, _cache, store) = fixture(&[("output-source/app.rs", b"needle\n")]);
    let cache = root.path().join("output");
    std::fs::create_dir(&cache).unwrap();
    std::fs::write(cache.join("artifact.rs"), b"needle\n").unwrap();
    let query = Query::parse("re:needle").unwrap();
    let files = CandidateFiles::list(
        &store,
        &query,
        &query.path.bind(&store.conn).unwrap(),
        &cache,
        &PathPrior::for_query(&query),
        &|_| None,
    )
    .unwrap();
    assert_eq!(files.paths, ["output-source/app.rs"]);
}

#[test]
fn first_matching_files_come_in_reading_order() {
    let mut files = numbered(300, "needle\nneedle\n");
    files.push(SourceFile::new("a.md", "needle\n"));
    let project = indexed(&files);
    let store = &project.store;
    let query = Query::parse("re:needle").unwrap();
    let found = files_matching(
        store,
        &query,
        &query.path.bind(&store.conn).unwrap(),
        project.cache.path(),
        &compile("needle").unwrap(),
        3,
        &QueryDeadline::start(),
    )
    .unwrap();
    assert_eq!(found, ["src/f0000.rs", "src/f0001.rs", "src/f0002.rs"]);
}

#[test]
fn oversized_reads_and_kinds_still_match() {
    let large = format!("{}needle\n", "x\n".repeat(1024 * 1024));
    let (_root, _cache, store) = fixture(&[
        ("large.txt", large.as_bytes()),
        ("lib.rs", b"fn needle() {}\nstruct Other;\n"),
    ]);
    assert_eq!(complete(&store, "re:needle").hits.len(), 2);
    let functions = complete(&store, "re:needle kind:function");
    assert_eq!(functions.lines(), ["lib.rs:1"]);
    assert_eq!(functions.hits[0].container(), Some("needle"));
}
