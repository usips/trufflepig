//! Caches holding only diagnostics.
use super::*;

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
