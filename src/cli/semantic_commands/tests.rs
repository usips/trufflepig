use anyhow::Result;

#[cfg(feature = "semantic")]
#[test]
fn preparation_wait_terminates_when_root_daemon_dies() -> Result<()> {
    let root = tp_test_support::try_scratch_dir()?;
    let cache = tp_test_support::try_scratch_dir()?;
    std::fs::write(root.path().join("source.rs"), "fn example() {}")?;
    let mut store = tp_index::store::Store::open(root.path(), cache.path())?;
    store.index()?;
    let receipt = tp_index::semantic_preparation::schedule(root.path(), cache.path())?;
    let result = super::preparation_wait::wait_until_terminal(
        root.path(),
        cache.path(),
        receipt.captured_generation,
    )?;
    assert!(result.is_terminal());
    assert_eq!(
        result.status.error.as_deref(),
        Some("preparation_daemon_stopped")
    );
    Ok(())
}

#[test]
fn preparation_wait_checks_for_a_listening_daemon() -> Result<()> {
    let cache = tp_test_support::try_scratch_dir()?;
    let listener = std::os::unix::net::UnixListener::bind(cache.path().join("daemon.sock"))?;
    assert!(tp_runtime::daemon_transport::running(cache.path()));
    // A child between fork and exec holds a copy of the descriptor.
    let inherited = listener.try_clone()?;
    tp_test_support::abandon_listener(listener);
    assert!(!tp_runtime::daemon_transport::running(cache.path()));
    drop(inherited);
    Ok(())
}

#[cfg(feature = "semantic")]
#[test]
fn waiting_without_a_generation_follows_the_first_publication_or_the_daemon() -> Result<()> {
    use super::preparation_wait::wait_until_terminal;
    let root = tp_test_support::try_scratch_dir()?;
    let cache = tp_test_support::try_scratch_dir()?;
    std::fs::write(root.path().join("source.rs"), "fn example() {}")?;
    let receipt = tp_index::semantic_preparation::schedule(root.path(), cache.path())?;
    assert_eq!(receipt.captured_generation, None);
    let stopped = wait_until_terminal(root.path(), cache.path(), None).unwrap_err();
    assert!(
        stopped.to_string().contains("request stays stored"),
        "{stopped}"
    );

    let listener = std::os::unix::net::UnixListener::bind(cache.path().join("daemon.sock"))?;
    let (index_root, index_cache) = (root.path().to_owned(), cache.path().to_owned());
    let daemon = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        let mut store = tp_index::store::Store::open(&index_root, &index_cache).unwrap();
        store.index().unwrap();
        tp_test_support::abandon_listener(listener);
    });
    let waited = wait_until_terminal(root.path(), cache.path(), None)?;
    daemon.join().unwrap();
    assert_eq!(waited.captured_generation, 1);
    assert_eq!(
        waited.status.error.as_deref(),
        Some("preparation_daemon_stopped")
    );
    Ok(())
}
