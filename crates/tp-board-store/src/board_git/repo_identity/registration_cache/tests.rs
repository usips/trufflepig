use super::*;
use tp_test_support::GitFixture;

#[test]
fn oversized_head_metadata_has_bounded_cached_diagnostics() {
    let fixture = GitFixture::new();
    fixture.commit("root");
    std::fs::write(fixture.root.join(".git/HEAD"), "a".repeat(8192)).unwrap();
    assert!(bounded_metadata(&fixture.root.join(".git/HEAD")).is_none());
    let cache = RepoIdentityCache::default();
    let first = cache
        .register(
            &fixture.root,
            "fixture-host",
            None,
            &BTreeMap::new(),
            Duration::from_secs(1),
        )
        .unwrap();
    assert!(first.registration.is_none());
    assert!(first.warning.is_some());
    assert!(first.status.unwrap().len() < 4096);
    let second = cache
        .register(
            &fixture.root,
            "fixture-host",
            None,
            &BTreeMap::new(),
            Duration::from_secs(1),
        )
        .unwrap();
    assert!(second.warning.is_none());
    assert!(second.status.is_some());
}

#[test]
fn registration_cache_invalidates_head_and_accepts_shallow_origin_override() {
    let fixture = GitFixture::new();
    fixture.commit("root");
    fixture.git(&["remote", "add", "origin", "https://example.test/repo.git"]);
    let cache = RepoIdentityCache::default();
    let initial = cache
        .register(
            &fixture.root,
            "fixture-host",
            None,
            &BTreeMap::new(),
            Duration::from_secs(5),
        )
        .unwrap()
        .registration
        .unwrap();
    fixture.git(&["switch", "--orphan", "other-root"]);
    fixture.commit("other root");
    let changed = cache
        .register(
            &fixture.root,
            "fixture-host",
            None,
            &BTreeMap::new(),
            Duration::from_secs(5),
        )
        .unwrap()
        .registration
        .unwrap();
    assert_ne!(initial.repo_key, changed.repo_key);
    std::fs::write(
        fixture.root.join(".git/shallow"),
        format!("{}\n", changed.root_commits[0]),
    )
    .unwrap();
    let first = cache
        .register(
            &fixture.root,
            "fixture-host",
            None,
            &BTreeMap::new(),
            Duration::from_secs(5),
        )
        .unwrap();
    assert!(first.registration.is_none());
    assert!(first.warning.is_some());
    let second = cache
        .register(
            &fixture.root,
            "fixture-host",
            None,
            &BTreeMap::new(),
            Duration::from_secs(5),
        )
        .unwrap();
    assert!(second.warning.is_none());
    assert_eq!(first.status, second.status);
    let overrides = BTreeMap::from([(
        "https://example.test/repo.git".into(),
        initial.repo_key.clone(),
    )]);
    let recovered = cache
        .register(
            &fixture.root,
            "other-host",
            Some(PlanId::new(1).unwrap()),
            &overrides,
            Duration::from_secs(5),
        )
        .unwrap()
        .registration
        .unwrap();
    assert_eq!(recovered.repo_key, initial.repo_key);
    assert_eq!(recovered.host, "other-host");
    assert_eq!(recovered.plan_id, Some(PlanId::new(1).unwrap()));
}

#[test]
fn concurrent_callers_share_one_probe_and_other_roots_are_not_blocked() {
    let busy = GitFixture::new();
    busy.commit("busy root");
    let other = GitFixture::new();
    other.commit("other root");
    let register = |cache: &RepoIdentityCache, root: &Path, timeout| {
        cache.register(root, "fixture-host", None, &BTreeMap::new(), timeout)
    };
    let cache = RepoIdentityCache::default();
    let busy_root = busy.root.canonicalize().unwrap();
    // Stand in for a caller whose Git run has not finished.
    assert!(cache.lock().running.insert(busy_root.clone()));
    let free = register(&cache, &other.root, Duration::from_secs(5)).unwrap();
    assert!(free.registration.is_some(), "another root proceeds");
    let waited = register(&cache, &busy.root, Duration::from_millis(50));
    assert!(waited.is_err(), "a waiter stops at its own deadline");

    std::thread::scope(|scope| {
        let waiters: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| register(&cache, &busy.root, Duration::from_secs(20))))
            .collect();
        drop(RunningProbe {
            cache: &cache,
            root: &busy_root,
        });
        let keys: BTreeSet<_> = waiters
            .into_iter()
            .map(|waiter| waiter.join().unwrap().unwrap())
            .map(|probe| probe.registration.unwrap().repo_key)
            .collect();
        assert_eq!(keys.len(), 1);
    });
    let probes = cache.lock();
    assert!(probes.running.is_empty());
    assert_eq!(probes.entries.len(), 2);
}
