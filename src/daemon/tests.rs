use super::AdmissionTier::Root;
use super::reconciler::{
    DEBOUNCE, MAX_DEBOUNCE, MAX_PACING, RECONCILE_INTERVAL, ReconcileSchedule,
    WATCHED_RECONCILE_INTERVAL, indexed_path,
};
use super::*;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

pub(super) fn scratch() -> tempfile::TempDir {
    tp_test_support::scratch("tp-daemon-")
}

#[test]
fn daemon_startup_lock_preserves_active_socket() {
    let scratch = scratch();
    let first = DaemonSocket::bind(scratch.path(), Root).unwrap();
    let inode = fs::metadata(&first.path).unwrap().ino();
    assert!(DaemonSocket::bind(scratch.path(), Root).is_err());
    assert_eq!(fs::metadata(&first.path).unwrap().ino(), inode);
    drop(first);
    assert!(!scratch.path().join(SOCKET_NAME).exists());
    assert!(DaemonSocket::bind(scratch.path(), Root).is_ok());
}

#[test]
fn daemon_startup_waits_for_the_unlinked_socket_lock() {
    let scratch = scratch();
    let first = DaemonSocket::bind(scratch.path(), Root).unwrap();
    fs::remove_file(&first.path).unwrap();
    let started = Arc::new(Barrier::new(2));
    let release = {
        let started = Arc::clone(&started);
        std::thread::spawn(move || {
            started.wait();
            std::thread::sleep(Duration::from_millis(100));
            drop(first);
        })
    };
    started.wait();
    let replacement = DaemonSocket::bind(scratch.path(), Root);
    release.join().unwrap();
    assert!(replacement.unwrap().path.exists());
}

#[test]
fn daemon_concurrent_startup_has_one_owner() {
    let scratch = scratch();
    let barrier = Arc::new(Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let path = scratch.path().to_owned();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                let socket = DaemonSocket::bind(&path, Root);
                barrier.wait();
                socket.is_ok()
            })
        })
        .collect();
    assert_eq!(
        threads
            .into_iter()
            .map(|thread| usize::from(thread.join().unwrap()))
            .sum::<usize>(),
        1
    );
}

#[test]
fn daemon_does_not_remove_non_socket() {
    let scratch = scratch();
    let path = scratch.path().join(SOCKET_NAME);
    fs::write(&path, b"user data").unwrap();
    assert!(DaemonSocket::bind(scratch.path(), Root).is_err());
    assert_eq!(fs::read(path).unwrap(), b"user data");
}

#[test]
fn daemon_preserves_unlocked_active_socket_and_recovers_stale_socket() {
    let scratch = scratch();
    let path = scratch.path().join(SOCKET_NAME);
    let listener = UnixListener::bind(&path).unwrap();
    let inode = fs::metadata(&path).unwrap().ino();
    assert!(DaemonSocket::bind(scratch.path(), Root).is_err());
    assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
    tp_test_support::abandon_listener(listener);
    assert!(DaemonSocket::bind(scratch.path(), Root).is_ok());
}

#[test]
fn daemon_reconciliation_has_debounce_deadline_and_periodic_recovery() {
    let start = Instant::now();
    let mut schedule = ReconcileSchedule::new(start, RECONCILE_INTERVAL);
    assert!(!schedule.due(start, true));
    assert!(!schedule.due(start + DEBOUNCE / 2, false));
    assert!(schedule.due(start + DEBOUNCE, false));
    let mut schedule = ReconcileSchedule::new(start, RECONCILE_INTERVAL);
    for millisecond in (0..1000).step_by(20) {
        assert!(!schedule.due(start + Duration::from_millis(millisecond), true));
    }
    assert!(schedule.due(start + MAX_DEBOUNCE, true));
    let mut schedule = ReconcileSchedule::new(start, RECONCILE_INTERVAL);
    assert!(schedule.due(start + RECONCILE_INTERVAL, false));
    let mut watched = ReconcileSchedule::new(start, WATCHED_RECONCILE_INTERVAL);
    assert!(!watched.due(start + RECONCILE_INTERVAL, false));
    assert!(watched.due(start + WATCHED_RECONCILE_INTERVAL, false));
}

#[test]
fn steady_edits_are_paced_by_the_last_pass() {
    let start = Instant::now();
    let pass = Duration::from_secs(1);
    let mut schedule = ReconcileSchedule::new(start, WATCHED_RECONCILE_INTERVAL);
    schedule.completed(start, pass);
    assert!(!schedule.due(start + DEBOUNCE, true));
    assert!(!schedule.due(start + pass * 3 - DEBOUNCE, true));
    assert!(
        schedule.due(start + pass * 3, false),
        "one quiet period is enough"
    );

    schedule.completed(start, Duration::from_secs(60));
    assert!(!schedule.due(start + MAX_PACING - DEBOUNCE, true));
    assert!(schedule.due(start + MAX_PACING, false));

    schedule.completed(start, pass);
    let idle = start + pass * 30;
    assert!(!schedule.due(idle, true));
    assert!(
        schedule.due(idle + DEBOUNCE, false),
        "an edit after a pause waits only for its debounce"
    );
}

#[test]
fn a_republish_request_lifts_pacing_but_not_the_debounce() {
    let start = Instant::now();
    let mut schedule = ReconcileSchedule::new(start, RECONCILE_INTERVAL);
    schedule.completed(start, Duration::from_secs(60));
    let asked = start + Duration::from_secs(1);
    assert_eq!(schedule.pending_wait(asked), None);
    assert!(!schedule.due(asked, true));
    let paced = schedule.pending_wait(asked).unwrap();
    assert!(
        paced > DEBOUNCE,
        "a paced change needs no debounce-rate polling"
    );
    schedule.republish_requested(asked);
    assert!(schedule.pending_wait(asked).unwrap() < DEBOUNCE);
    assert!(!schedule.due(asked + DEBOUNCE / 2, false));
    assert!(schedule.due(asked + DEBOUNCE, false));

    let mut unwatched = ReconcileSchedule::new(start, RECONCILE_INTERVAL);
    unwatched.republish_requested(start);
    assert!(unwatched.due(start + DEBOUNCE, false));
}

#[test]
fn watcher_ignores_churn_in_pruned_build_and_vcs_trees() {
    let root = Path::new("/repo");
    assert!(indexed_path(root, Path::new("/repo/src/lib.rs")));
    assert!(indexed_path(root, Path::new("/elsewhere/x")));
    for pruned in [
        "/repo/target/debug/x.o",
        "/repo/.git/index",
        "/repo/web/node_modules/a/b.js",
    ] {
        assert!(!indexed_path(root, Path::new(pruned)), "{pruned}");
    }
}

#[test]
fn daemon_shutdown_releases_inherited_lock_and_listener() {
    let scratch = scratch();
    let socket = DaemonSocket::bind(scratch.path(), Root).unwrap();
    // Copies as a child holds them between fork and exec.
    let inherited = socket._lock.try_clone().unwrap();
    let inherited_listener = socket.listener.try_clone().unwrap();
    assert!(tp_runtime::daemon_transport::running(scratch.path()));
    drop(socket);
    assert!(!tp_runtime::daemon_transport::running(scratch.path()));
    let replacement = DaemonSocket::bind(scratch.path(), Root).unwrap();
    drop((inherited, inherited_listener));
    assert!(replacement.path.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn daemon_bind_preserves_a_socket_when_its_backlog_probe_times_out() {
    let scratch = scratch();
    let path = scratch.path().join(SOCKET_NAME);
    let listener = tp_test_support::backlog_zero_listener(&path);
    let first =
        socket_connect::connect_by(&path, &QueryDeadline::after(Duration::from_secs(1))).unwrap();
    let original_inode = fs::symlink_metadata(&path).unwrap().ino();

    let error = DaemonSocket::bind(scratch.path(), Root)
        .err()
        .expect("a full listener backlog must not be treated as a stale socket");

    assert!(
        error
            .to_string()
            .contains("inspect existing repository socket")
    );
    let metadata = fs::symlink_metadata(&path).unwrap();
    assert!(metadata.file_type().is_socket());
    assert_eq!(metadata.ino(), original_inode);
    drop(first);
    drop(listener);
}

#[test]
fn pruned_watch_dirs_skip_worktrees_build_trees_and_nested_repos() {
    let scratch = scratch();
    let root = scratch.path().join("repo");
    let cache = scratch.path().join("cache");
    fs::create_dir_all(root.join("src/nested")).unwrap();
    fs::create_dir_all(root.join(".git/objects")).unwrap();
    fs::create_dir_all(root.join("target/debug")).unwrap();
    fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    fs::create_dir_all(root.join(".trufflepig/state")).unwrap();
    fs::create_dir_all(root.join(".worktrees/wt-1/src")).unwrap();
    fs::create_dir_all(root.join("vendor/subrepo/.git")).unwrap();
    fs::create_dir_all(&cache).unwrap();

    assert!(!indexed_path(
        &root,
        &root.join(".worktrees/wt-1/src/lib.rs")
    ));
    let dirs = reconciler::collect_watch_dirs(&root, &root, &cache, 64).unwrap();
    assert!(dirs.contains(&root));
    assert!(dirs.contains(&root.join("src")));
    assert!(dirs.contains(&root.join("src/nested")));
    assert!(dirs.contains(&root.join("vendor")));
    assert!(!dirs.iter().any(|p| p.ends_with(".git")
        || p.ends_with("target")
        || p.ends_with("node_modules")
        || p.ends_with(".trufflepig")
        || p.ends_with(".worktrees")
        || p.ends_with("subrepo")));
    // Exceeding the watch cap returns None so the daemon falls back to polling.
    assert!(reconciler::collect_watch_dirs(&root, &root, &cache, 2).is_none());
}
