use crate::system::sweep::{SWEEP_GRACE, sweep};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Indexes a repository at `root` into `<base>/history` and returns its cache.
fn history_for(base: &Path, root: &Path) -> PathBuf {
    fs::create_dir_all(root).unwrap();
    for args in [
        &["init", "-q"][..],
        &["commit", "-q", "--allow-empty", "-m", "root"],
    ] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=Test", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgSign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }
    let history = base.join("history");
    let cache =
        tp_history::history_worker::resolve_cache(root, None, Some(history.as_path())).unwrap();
    tp_history::History::open(root, &cache)
        .unwrap()
        .index()
        .unwrap();
    cache
}

fn swept(base: &Path) -> Vec<PathBuf> {
    let later = SystemTime::now() + 2 * SWEEP_GRACE;
    sweep(base, base.parent(), later, SWEEP_GRACE).removed_histories
}

#[test]
fn deleted_repositories_lose_their_history_after_the_grace_period() {
    let scratch = tp_test_support::scratch("tp-history-sweep-");
    let base = scratch.path().join("base");
    let live = history_for(&base, &scratch.path().join("source/live"));
    let gone = history_for(&base, &scratch.path().join("source/gone"));
    assert!(swept(&base).is_empty());
    fs::remove_dir_all(scratch.path().join("source/gone")).unwrap();
    let recent = sweep(&base, base.parent(), SystemTime::now(), SWEEP_GRACE);
    assert!(recent.removed_histories.is_empty(), "{recent:?}");
    assert_eq!(swept(&base), vec![gone.clone()]);
    assert!(!gone.exists());
    assert!(live.join("history-v2.sqlite3").is_file());
}

#[test]
fn an_empty_mount_point_does_not_count_as_deletion() {
    let scratch = tp_test_support::scratch("tp-history-sweep-");
    let base = scratch.path().join("base");
    // Unmounting leaves the mount point behind, empty: once the checkout itself,
    // once a directory above it.
    let checkout = scratch.path().join("volume");
    let nested = scratch.path().join("mount");
    let caches = [
        history_for(&base, &checkout),
        history_for(&base, &nested.join("work/repo")),
    ];
    for mount in [&checkout, &nested] {
        fs::remove_dir_all(mount).unwrap();
        fs::create_dir(mount).unwrap();
    }
    assert!(swept(&base).is_empty());
    assert!(caches.iter().all(|cache| cache.is_dir()));
}

#[test]
fn an_unreadable_parent_does_not_count_as_deletion() {
    let scratch = tp_test_support::scratch("tp-history-sweep-");
    let base = scratch.path().join("base");
    let parent = scratch.path().join("private");
    let cache = history_for(&base, &parent.join("repo"));
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o000)).unwrap();
    let removed = swept(&base);
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(removed.is_empty(), "{removed:?}");
    assert!(cache.is_dir());
}
