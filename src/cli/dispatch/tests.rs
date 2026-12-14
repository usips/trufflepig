mod cache_read;
mod cache_recovery;

use super::*;
use std::time::Duration;
use tp_index::source;

fn words(words: &[&str]) -> Arguments {
    crate::cli::parse(
        &words
            .iter()
            .map(|word| (*word).to_owned())
            .collect::<Vec<_>>(),
    )
    .unwrap()
}

/// A cold reader polls a competing writer only within its maintenance slice.
#[test]
fn client_reconcile_bounds_a_cold_wait_behind_a_daemon_scan() {
    let root = tp_test_support::scratch_dir();
    let cache = tp_test_support::scratch_dir();
    std::fs::write(root.path().join("lib.rs"), "pub fn leased() {}\n").unwrap();
    let lease = std::fs::File::create(cache.path().join("index.lock")).unwrap();
    fs2::FileExt::lock_exclusive(&lease).unwrap();
    let started = std::time::Instant::now();
    let Err(error) = read_store(
        root.path(),
        cache.path(),
        &words(&["--no-daemon", "search", "sym:leased"]),
        false,
        &QueryDeadline::start(),
    ) else {
        panic!("a cold reader cannot publish while the writer lease is held");
    };
    assert!(is_index_warming(&error), "{error:#}");
    assert!(error.to_string().contains("trufflepig index"), "{error:#}");
    assert!(started.elapsed() < Duration::from_secs(3), "{error:#}");
    drop(lease);
}

/// Direct path reads need no publication, with or without a serving daemon.
#[test]
fn warming_path_reads_leave_the_index_untouched() {
    let root = tp_test_support::scratch_dir();
    let cache = tp_test_support::scratch_dir();
    std::fs::write(root.path().join("lib.rs"), "pub fn early() {}\n").unwrap();
    let deadline = QueryDeadline::start();
    for (args, daemon_running) in [
        (vec!["show", "lib.rs"], true),
        (vec!["show", "lib.rs"], false),
        (vec!["--no-daemon", "show", "lib.rs"], false),
    ] {
        let (store, _) = read_store(
            root.path(),
            cache.path(),
            &words(&args),
            daemon_running,
            &deadline,
        )
        .unwrap();
        let shown = source::show(&store, "lib.rs", &OutputBudget::new(2_000).unwrap()).unwrap();
        assert!(shown.contains("pub fn early()"), "{shown}");
        assert!(!cache.path().join("index.sqlite3").exists());
    }
    let Err(error) = read_store(
        root.path(),
        cache.path(),
        &words(&["show", "sym:early"]),
        true,
        &deadline,
    ) else {
        panic!("warming symbol read should return an index_warming error");
    };
    assert!(is_index_warming(&error), "{error:#}");
}
