//! Preparation requests before publication or while another writer holds the cache.
use super::*;
use rusqlite::Connection;
use std::cell::Cell;
use std::rc::Rc;

fn unindexed() -> Result<(TempDir, TempDir)> {
    let root = tp_test_support::try_scratch_dir()?;
    fs::write(root.path().join("source.rs"), "fn one() {}\n")?;
    Ok((root, tp_test_support::try_scratch_dir()?))
}

#[test]
fn search_opt_in_creates_no_sqlite_state_and_belongs_to_one_root() -> Result<()> {
    let (root, cache) = fixture("fn one() {}\n")?;
    let (other, _) = unindexed()?;
    request_from_search(root.path(), cache.path())?;
    assert!(!preparation_cache::PreparationCache::exists(cache.path()));
    assert!(!has_pending_request(other.path(), cache.path())?);
    assert!(has_pending_request(root.path(), cache.path())?);
    Ok(())
}

#[test]
fn search_opt_in_survives_a_held_writer_and_coalesces_after_completion() -> Result<()> {
    let (root, cache) = fixture("fn one() {}\n")?;
    let preparation = preparation_cache::PreparationCache::open(root.path(), cache.path())?;
    assert!(!has_pending_request(root.path(), cache.path())?);
    preparation.db.execute_batch("BEGIN IMMEDIATE")?;
    request_from_search(root.path(), cache.path())?;
    assert_eq!(preparation.requested_generation()?, 0);
    preparation.db.execute_batch("ROLLBACK")?;
    drop(preparation);

    // The daemon discovers the request after the caller has gone.
    assert!(has_pending_request(root.path(), cache.path())?);
    let mut manager = PreparationManager::new(successful_worker());
    let receipt = manager.schedule(root.path(), cache.path())?;
    manager.stop_and_join();
    assert_eq!(receipt.captured_generation, Some(1));
    assert_eq!(
        status(root.path(), cache.path())?.state,
        PreparationState::Completed
    );
    request_from_search(root.path(), cache.path())?;
    assert!(!has_pending_request(root.path(), cache.path())?);

    fs::write(root.path().join("source.rs"), "fn two() {}\n")?;
    Store::open(root.path(), cache.path())?.index()?;
    assert!(has_pending_request(root.path(), cache.path())?);
    Ok(())
}

#[test]
fn a_request_before_the_index_is_stored_and_answered_by_the_first_publication() -> Result<()> {
    let (root, cache) = unindexed()?;
    let manager = PreparationManager::new(successful_worker());
    let early = manager.retry(root.path(), cache.path())?;
    assert_eq!((early.captured_generation, early.coalesced), (None, false));
    assert!(manager.schedule(root.path(), cache.path())?.coalesced);
    assert!(
        !cache.path().join("index.sqlite3").exists(),
        "asking must not create an empty index"
    );
    assert_eq!(published_generation(root.path(), cache.path())?, None);
    let waiting = status(root.path(), cache.path())?;
    assert_eq!(
        (waiting.generation, waiting.state),
        (0, PreparationState::Idle)
    );
    assert!(waiting.error.unwrap().starts_with("index_warming"));

    Store::open(root.path(), cache.path())?.index()?;

    // What the daemon asks after its first pass and on each later tick.
    assert!(has_pending_request(root.path(), cache.path())?);
    manager.schedule(root.path(), cache.path())?;
    let done = manager.wait_timeout(root.path(), cache.path(), 1, Duration::from_secs(5))?;
    assert_eq!(done.state, PreparationState::Completed);
    assert!(!has_pending_request(root.path(), cache.path())?);
    Ok(())
}

/// Every state a writer leaves between creating the file and publishing.
#[test]
fn a_half_created_index_stores_the_request_instead_of_failing() -> Result<()> {
    let meta = "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);";
    let generation = "INSERT INTO meta VALUES('generation','0');";
    let epoch = "INSERT INTO meta VALUES('index_epoch','e');";
    for steps in [
        String::new(),
        "PRAGMA journal_mode=WAL;".into(),
        format!("PRAGMA journal_mode=WAL;{meta}"),
        format!("PRAGMA journal_mode=WAL;{meta}{generation}"),
        format!("PRAGMA journal_mode=WAL;{meta}{generation}{epoch}"),
    ] {
        let (root, cache) = unindexed()?;
        let writer = Connection::open(cache.path().join("index.sqlite3"))?;
        writer.execute_batch(&steps)?;
        let receipt = retry(root.path(), cache.path())?;
        assert_eq!(receipt.captured_generation, None, "{steps:?}");
        assert_eq!(
            status(root.path(), cache.path())?.generation,
            0,
            "{steps:?}"
        );
    }
    // Everything but a publication, as the real writer leaves it.
    let (root, cache) = unindexed()?;
    let writer = Store::open(root.path(), cache.path())?;
    assert_eq!(retry(root.path(), cache.path())?.captured_generation, None);
    drop(writer);
    Ok(())
}

#[test]
fn an_index_of_another_root_is_still_refused() -> Result<()> {
    let (_root, cache) = fixture("fn one() {}\n")?;
    let (other, _) = unindexed()?;
    let error = retry(other.path(), cache.path()).unwrap_err();
    assert!(
        error.to_string().contains("another repository root"),
        "{error}"
    );
    Ok(())
}

/// The daemon's check lands between the creation of the request's file and tables.
#[test]
fn a_check_during_the_first_request_sees_no_request_instead_of_an_error() -> Result<()> {
    let (root, cache) = fixture("fn one() {}\n")?;
    let seen = Rc::new(Cell::new(None));
    let (seen_by_check, checked_root, checked_cache) = (
        Rc::clone(&seen),
        root.path().to_owned(),
        cache.path().to_owned(),
    );
    preparation_cache::run_between_file_and_tables(move || {
        let pending = has_pending_request(&checked_root, &checked_cache);
        seen_by_check.set(Some(pending.map_err(|error| error.to_string())));
    });

    schedule(root.path(), cache.path())?;

    assert_eq!(seen.take(), Some(Ok(false)));
    assert!(has_pending_request(root.path(), cache.path())?);
    Ok(())
}
