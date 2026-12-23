use super::*;

/// A cache recording `common_dir` in the database `name`.
fn cache_for(parent: &Path, name: &str, common_dir: &Path) -> PathBuf {
    let cache = parent.join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let conn = Connection::open(cache.join(name)).unwrap();
    conn.execute_batch("CREATE TABLE identity(common_dir TEXT NOT NULL)")
        .unwrap();
    conn.execute(
        "INSERT INTO identity VALUES(?1)",
        [tp_kernel::path_codec::encode_path(common_dir)],
    )
    .unwrap();
    cache
}

#[test]
fn removes_only_caches_whose_repository_is_deleted() {
    for name in [HISTORY_DATABASE, storage::LEGACY_DATABASE] {
        let scratch = tp_test_support::scratch_dir();
        let common = Path::new("/repository/.git");
        let cache = cache_for(scratch.path(), name, common);
        assert_eq!(remove_deleted_repository(&cache, |_| false).unwrap(), None);
        assert!(cache.join(name).is_file());
        let removed = remove_deleted_repository(&cache, |path| path == common).unwrap();
        assert_eq!(removed.as_deref(), Some(common));
        assert!(!cache.exists());
    }
}

#[test]
fn a_running_worker_or_writer_defers_removal() {
    let scratch = tp_test_support::scratch_dir();
    let cache = cache_for(scratch.path(), HISTORY_DATABASE, Path::new("/gone/.git"));
    for lease in ["worker.lock", "worker-v2.lock", "publication.lock"] {
        let held = std::fs::File::create(cache.join(lease)).unwrap();
        fs2::FileExt::try_lock_exclusive(&held).unwrap();
        assert_eq!(
            remove_deleted_repository(&cache, |_| true).unwrap(),
            None,
            "{lease}"
        );
        assert!(cache.join(HISTORY_DATABASE).is_file());
        // A parallel test's child may inherit the file, so closing it is not enough.
        fs2::FileExt::unlock(&held).unwrap();
    }
    assert!(
        remove_deleted_repository(&cache, |_| true)
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_cache_that_names_no_repository_stays() {
    let scratch = tp_test_support::scratch_dir();
    assert_eq!(
        remove_deleted_repository(scratch.path(), |_| true).unwrap(),
        None
    );
    assert!(scratch.path().is_dir());
}
