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
    let result = super::semantic_handlers::wait_until_terminal(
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
