use super::*;
use tp_index::store::Store;

fn scratch() -> tempfile::TempDir {
    tp_test_support::scratch("tp-sweep-")
}

/// Sweeps with the scratch directory holding `base` as the user's home.
fn sweep_now(base: &Path) -> SweepReport {
    sweep(base, base.parent(), SystemTime::now(), SWEEP_GRACE)
}

/// Creates a published cache under `base` for `root`, returning both paths.
fn cache_for(base: &Path, root: &Path, name: &str) -> PathBuf {
    fs::create_dir_all(root).unwrap();
    fs::write(root.join("lib.rs"), "fn swept() {}\n").unwrap();
    let cache = base.join(name);
    Store::open(root, &cache).unwrap().index().unwrap();
    cache
}

fn age(path: &Path, by: Duration) {
    fs::File::open(path)
        .unwrap()
        .set_modified(SystemTime::now() - by)
        .unwrap();
}

fn age_cache(cache: &Path) {
    age(&cache.join("index.sqlite3"), 2 * SWEEP_GRACE);
    age(cache, 2 * SWEEP_GRACE);
}

#[test]
fn sweep_evicts_vanished_root_and_keeps_live_root() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    let roots = scratch.path().join("roots");
    let live = cache_for(&base, &roots.join("live"), "live-cache");
    let gone = cache_for(&base, &roots.join("gone"), "gone-cache");
    let gone_root = roots.join("gone").canonicalize().unwrap();
    fs::remove_dir_all(&gone_root).unwrap();
    age_cache(&live);
    age_cache(&gone);
    let evicted = sweep_now(&base).evicted;
    assert_eq!(evicted.len(), 1, "{evicted:?}");
    assert_eq!(evicted[0].cache, gone);
    assert_eq!(evicted[0].root, gone_root);
    assert_eq!(evicted[0].reason, EvictionReason::RootDeleted);
    assert!(!evicted[0].daemon_stopped);
    assert!(!gone.exists());
    assert!(live.join("index.sqlite3").is_file());
    assert!(sweep_now(&base).evicted.is_empty());
}

#[test]
fn sweep_respects_grace_period() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    let root = scratch.path().join("roots").join("gone");
    let cache = cache_for(&base, &root, "gone-cache");
    fs::remove_dir_all(&root).unwrap();
    assert!(sweep_now(&base).evicted.is_empty());
    assert!(cache.join("index.sqlite3").is_file());
    age(&cache.join("index.sqlite3"), 2 * SWEEP_GRACE);
    assert!(sweep_now(&base).evicted.is_empty());
    age(&cache, 2 * SWEEP_GRACE);
    assert_eq!(sweep_now(&base).evicted.len(), 1);
    assert!(!cache.exists());
}

#[test]
fn sweep_ignores_dirs_without_index() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    let history = base.join("history");
    fs::create_dir_all(&history).unwrap();
    fs::write(history.join("history.sqlite3"), b"kept").unwrap();
    fs::write(base.join("stray-file"), b"kept").unwrap();
    age(&history, 2 * SWEEP_GRACE);
    assert!(sweep_now(&base).evicted.is_empty());
    assert!(history.join("history.sqlite3").is_file());
    assert!(
        sweep_now(&scratch.path().join("missing"))
            .evicted
            .is_empty()
    );
}

#[test]
fn sweep_evicts_marked_cache_without_index() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    let root = scratch.path().join("roots").join("worktree");
    fs::create_dir_all(&root).unwrap();
    let cache = base.join("worktree-cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("results.sqlite3"), b"results").unwrap();
    record_cache_root(&cache, &root.canonicalize().unwrap());
    age(&cache.join(CACHE_ROOT_MARKER), 2 * SWEEP_GRACE);
    age(&cache, 2 * SWEEP_GRACE);
    assert!(sweep_now(&base).evicted.is_empty());
    fs::remove_dir_all(&root).unwrap();
    let evicted = sweep_now(&base).evicted;
    assert_eq!(evicted.len(), 1, "{evicted:?}");
    assert!(!cache.exists());
}

/// Records `root` in a marker-only cache, so the root never has to exist.
fn marked_cache(base: &Path, root: &Path, name: &str) -> PathBuf {
    let cache = base.join(name);
    fs::create_dir_all(&cache).unwrap();
    record_cache_root(&cache, root);
    age(&cache.join(CACHE_ROOT_MARKER), 2 * SWEEP_GRACE);
    age(&cache, 2 * SWEEP_GRACE);
    cache
}

#[test]
fn sweep_evicts_deleted_worktree_whose_parent_is_gone() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    let worktrees = scratch.path().join("repo").join(".worktrees");
    let cache = cache_for(&base, &worktrees.join("lane"), "worktree-cache");
    fs::remove_dir_all(&worktrees).unwrap();
    age_cache(&cache);
    let evicted = sweep_now(&base).evicted;
    assert_eq!(evicted.len(), 1, "{evicted:?}");
    assert!(!cache.exists());
}

#[test]
fn sweep_keeps_roots_that_may_be_on_unmounted_volumes() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    // `/proc` is a mount point on another device, like an unmounted volume's parent mount.
    let mounted = marked_cache(
        &base,
        Path::new("/proc/trufflepig-unmounted-volume/repo"),
        "mounted-cache",
    );
    let blocker = scratch.path().join("not-a-directory");
    fs::write(&blocker, b"file").unwrap();
    let shadowed = marked_cache(&base, &blocker.join("repo"), "shadowed-cache");
    // A home of `/` puts both roots in scope, so the device and shape checks decide.
    let swept = sweep(&base, Some(Path::new("/")), SystemTime::now(), SWEEP_GRACE);
    assert!(swept.evicted.is_empty(), "{swept:?}");
    assert!(mounted.join(CACHE_ROOT_MARKER).is_file());
    assert!(shadowed.join(CACHE_ROOT_MARKER).is_file());
}

#[test]
fn sweep_keeps_removable_media_root_outside_home_on_the_same_filesystem() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    let home = scratch.path().join("home");
    // udisks removes `/media/$USER/<label>` on unmount, leaving `/media/$USER` on the root filesystem.
    let media_user = scratch.path().join("media").join("josh");
    fs::create_dir_all(&media_user).unwrap();
    let media = marked_cache(&base, &media_user.join("USB").join("repo"), "media-cache");
    let worktree = cache_for(&base, &home.join("repo/.worktrees/lane"), "worktree-cache");
    fs::remove_dir_all(home.join("repo/.worktrees")).unwrap();
    age_cache(&worktree);
    let evicted = sweep(&base, Some(&home), SystemTime::now(), SWEEP_GRACE).evicted;
    assert_eq!(evicted.len(), 1, "{evicted:?}");
    assert_eq!(evicted[0].cache, worktree);
    assert!(media.join(CACHE_ROOT_MARKER).is_file());
}

#[test]
fn sweep_removes_orphan_stage_only_when_writer_lease_is_free() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    let cache = cache_for(&base, &scratch.path().join("roots").join("live"), "live");
    let orphan = cache.join("stage-orphan");
    let checkpoint = cache.join("stage-index-checkpoint");
    fs::create_dir_all(&orphan).unwrap();
    fs::write(orphan.join("index.sqlite3"), b"partial").unwrap();
    fs::create_dir_all(&checkpoint).unwrap();
    let lease = OpenOptions::new()
        .read(true)
        .write(true)
        .open(cache.join("index.lock"))
        .unwrap();
    lease.try_lock_exclusive().unwrap();
    let locked = sweep_now(&base);
    assert!(locked.removed_stages.is_empty(), "{locked:?}");
    assert!(orphan.join("index.sqlite3").is_file());
    drop(lease);
    let unlocked = sweep_now(&base);
    assert_eq!(unlocked.removed_stages, vec![orphan.clone()]);
    assert!(unlocked.evicted.is_empty());
    assert!(!orphan.exists());
    assert!(checkpoint.is_dir());
    assert!(cache.join("index.sqlite3").is_file());
}

/// Records `age` as the time since the cache's last use.
fn unused_for(cache: &Path, by: Duration) {
    age(&cache.join("last-used"), by);
    age_cache(cache);
}

#[test]
fn sweep_evicts_only_caches_unused_past_the_idle_limit() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    let roots = scratch.path().join("roots");
    let idle = cache_for(&base, &roots.join("idle"), "idle-cache");
    let recent = cache_for(&base, &roots.join("recent"), "recent-cache");
    unused_for(&idle, CACHE_IDLE_LIMIT + SWEEP_GRACE);
    unused_for(&recent, CACHE_IDLE_LIMIT - SWEEP_GRACE);
    let evicted = sweep_now(&base).evicted;
    assert_eq!(evicted.len(), 1, "{evicted:?}");
    assert_eq!(evicted[0].cache, idle);
    assert_eq!(evicted[0].reason, EvictionReason::Idle);
    assert!(!idle.exists());
    assert!(roots.join("idle/lib.rs").is_file());
    assert!(recent.join("index.sqlite3").is_file());
}

#[test]
fn opening_a_store_renews_an_idle_cache() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    let root = scratch.path().join("roots").join("live");
    let cache = cache_for(&base, &root, "cache");
    unused_for(&cache, 2 * CACHE_IDLE_LIMIT);
    let deadline = tp_runtime::query_deadline::QueryDeadline::after(Duration::from_secs(5));
    Store::open_read(&root, &cache, deadline).unwrap();
    age_cache(&cache);
    assert!(sweep_now(&base).evicted.is_empty());
    assert!(cache.join("index.sqlite3").is_file());
}

#[test]
fn sweep_removes_an_obsolete_index_but_keeps_its_embeddings() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    let root = scratch.path().join("roots").join("live");
    let cache = cache_for(&base, &root, "cache");
    fs::write(cache.join("embeddings.sqlite"), b"vectors").unwrap();
    Connection::open(cache.join("index.sqlite3"))
        .unwrap()
        .pragma_update(None, "user_version", 1)
        .unwrap();
    unused_for(&cache, CACHE_IDLE_LIMIT / 2);
    let daemon = acquire_daemon_lock(&cache, Duration::ZERO).unwrap();
    assert!(sweep_now(&base).removed_indexes.is_empty());
    drop(daemon);
    age_cache(&cache);
    let swept = sweep_now(&base);
    assert_eq!(swept.removed_indexes, vec![cache.join("index.sqlite3")]);
    assert!(swept.evicted.is_empty());
    assert!(!cache.join("index.sqlite3").exists());
    assert!(cache.join("embeddings.sqlite").is_file());
    // The remaining cache keeps its age, so it still expires on schedule.
    age(&cache.join(CACHE_ROOT_MARKER), 2 * SWEEP_GRACE);
    age(&cache, 2 * SWEEP_GRACE);
    let later = SystemTime::now() + CACHE_IDLE_LIMIT / 2 + SWEEP_GRACE;
    let expired = sweep(&base, base.parent(), later, SWEEP_GRACE).evicted;
    assert_eq!(expired.len(), 1, "{expired:?}");
    assert_eq!(expired[0].reason, EvictionReason::Idle);
}

#[test]
fn sweep_removes_rootless_diagnostics_only_past_the_idle_limit() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    let cache = |digit: &str, extra: Option<&str>, unused: Duration| {
        let cache = base.join(digit.repeat(64));
        fs::create_dir_all(cache.join("diagnostics")).unwrap();
        fs::write(cache.join("diagnostics/sessions.sqlite3"), b"").unwrap();
        fs::write(cache.join("daemon.lock"), b"").unwrap();
        if let Some(extra) = extra {
            fs::write(cache.join(extra), b"kept").unwrap();
        }
        age(&cache.join("diagnostics/sessions.sqlite3"), unused);
        age(&cache, unused);
        cache
    };
    let past = CACHE_IDLE_LIMIT + SWEEP_GRACE;
    let idle = cache("a", None, past);
    let recent = cache("b", None, CACHE_IDLE_LIMIT - SWEEP_GRACE);
    let other = cache("c", Some("embeddings.sqlite"), past);
    // Only a directory named like a root cache is one.
    let named = base.join("evaluation");
    fs::create_dir_all(named.join("diagnostics")).unwrap();
    fs::write(named.join("diagnostics/sessions.sqlite3"), b"").unwrap();
    age(&named.join("diagnostics/sessions.sqlite3"), past);
    let leased = acquire_daemon_lock(&idle, Duration::ZERO).unwrap();
    assert!(sweep_now(&base).removed_diagnostics.is_empty());
    // A parallel test's child may inherit the file, so closing it is not enough.
    FileExt::unlock(&leased).unwrap();
    assert_eq!(sweep_now(&base).removed_diagnostics, vec![idle.clone()]);
    assert!(!idle.exists());
    assert!(recent.is_dir() && other.is_dir() && named.is_dir());
}

#[test]
fn sweep_evicts_marked_diagnostics_whose_root_is_gone() {
    let scratch = scratch();
    let base = scratch.path().join("base");
    let root = scratch.path().join("roots").join("gone");
    let cache = marked_cache(&base, &root, &"d".repeat(64));
    fs::create_dir_all(root.parent().unwrap()).unwrap();
    fs::create_dir(cache.join("diagnostics")).unwrap();
    age(&cache, 2 * SWEEP_GRACE);
    let evicted = sweep_now(&base).evicted;
    assert_eq!(evicted.len(), 1, "{evicted:?}");
    assert_eq!(evicted[0].reason, EvictionReason::RootDeleted);
}
