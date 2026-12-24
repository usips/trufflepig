#[cfg(target_os = "linux")]
mod replaced_executable;

use super::registration::REGISTRATIONS;
use super::*;
use crate::{History, HistoryError};

fn register(root: &Path, cache: &Path) -> Result<RegistrationLease> {
    RegistrationLease::acquire(root, cache)
}

#[test]
fn a_root_stays_registered_while_any_daemon_holds_it() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let root = directory.path().join("root");
    let cache = directory.path().join("history");
    fs::create_dir(&root)?;
    let first = register(&root, &cache)?;
    let second = register(&root, &cache)?;
    let registered = vec![root.canonicalize()?];
    assert_eq!(active_roots(&cache)?, registered);
    drop(first);
    assert!(second.is_current());
    assert_eq!(active_roots(&cache)?, registered);
    drop(second);
    assert!(active_roots(&cache)?.is_empty());
    assert_eq!(fs::read_dir(cache.join(REGISTRATIONS))?.count(), 0);
    let _renewed = register(&root, &cache)?;
    assert_eq!(active_roots(&cache)?, registered);
    Ok(())
}

#[test]
fn worktrees_have_independent_leases() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let cache = directory.path().join("history");
    let left = directory.path().join("left");
    let right = directory.path().join("right");
    fs::create_dir(&left)?;
    fs::create_dir(&right)?;
    let ended = register(&left, &cache)?;
    let _held = register(&right, &cache)?;
    assert_eq!(active_roots(&cache)?.len(), 2);
    drop(ended);
    assert_eq!(active_roots(&cache)?, vec![right.canonicalize()?]);
    Ok(())
}

#[test]
fn a_lease_notices_that_its_registration_was_removed() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let lease = register(directory.path(), &directory.path().join("history"))?;
    assert!(lease.is_current());
    fs::remove_dir_all(directory.path().join("history"))?;
    assert!(!lease.is_current());
    Ok(())
}

#[test]
fn worker_lock_excludes_duplicates_and_releases_on_exit() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    assert!(!is_running(directory.path())?);
    let first = worker_lock(directory.path())?;
    first.try_lock().map_err(std::io::Error::from)?;
    assert!(is_running(directory.path())?);
    let second = worker_lock(directory.path())?;
    assert_eq!(
        second
            .try_lock()
            .map_err(std::io::Error::from)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    serve(directory.path())?;
    drop(first);
    assert!(!is_running(directory.path())?);
    second.try_lock().map_err(std::io::Error::from)?;
    drop(second);
    serve(directory.path())?;
    let recovered = worker_lock(directory.path())?;
    recovered.try_lock().map_err(std::io::Error::from)?;
    Ok(())
}

#[test]
fn missing_worker_executable_preserves_io_cause_and_history_context() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let root = directory.path().join("repository-root");
    let cache = directory.path().join("history-cache");
    fs::create_dir(&root)?;
    fs::create_dir(&cache)?;
    let executable = directory.path().join("missing-history-worker");

    let error = match spawn_worker(&executable, &root, &cache) {
        Ok(_) => panic!("missing history worker executable unexpectedly started"),
        Err(error) => error,
    };
    let message = tp_kernel::coded_error::format_chain(&error);
    assert!(
        error.has_io_error_kind(|kind| kind == std::io::ErrorKind::NotFound),
        "{message}"
    );
    assert!(message.contains("background_spawn_failed:"), "{message}");
    assert!(message.contains("history worker"), "{message}");
    assert!(message.contains("missing-history-worker"), "{message}");
    assert!(message.contains("history-cache"), "{message}");
    Ok(())
}

#[test]
fn worker_exit_unlocks_despite_an_inherited_file_description() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let owner = worker_lock(directory.path())?;
    owner.try_lock().map_err(std::io::Error::from)?;
    // A dup retains the same open-file description as a fork before exec.
    let inherited = owner.try_clone()?;
    drop(owner);
    assert!(!is_running(directory.path())?);
    drop(inherited);
    Ok(())
}

#[test]
fn oversized_or_malformed_leases_do_not_keep_worker_alive() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let cache = directory.path();
    private_directory(&cache.join(REGISTRATIONS))?;
    fs::write(cache.join(REGISTRATIONS).join("malformed"), b"{broken")?;
    let oversized = File::create(cache.join(REGISTRATIONS).join("oversized"))?;
    oversized.set_len(1024 * 1024)?;
    serve(cache)?;
    assert_eq!(fs::read_dir(cache.join(REGISTRATIONS))?.count(), 0);
    Ok(())
}

#[test]
fn registration_cache_is_private() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let cache = directory.path().join("cache");
    let _lease = register(directory.path(), &cache)?;
    assert_eq!(fs::metadata(&cache)?.permissions().mode() & 0o777, 0o700);
    let registration = fs::read_dir(cache.join(REGISTRATIONS))?
        .next()
        .unwrap()?
        .path();
    assert_eq!(
        fs::metadata(registration)?.permissions().mode() & 0o777,
        0o600
    );
    Ok(())
}

#[test]
fn running_worker_stops_after_its_last_lease_expires() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let cache = directory.path().join("cache");
    let lease = register(directory.path(), &cache)?;
    let (finished, receive) = std::sync::mpsc::channel();
    let worker_cache = cache.clone();
    let thread = std::thread::spawn(move || {
        let _ = finished.send(serve(&worker_cache));
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let lock = worker_lock(&cache)?;
        if lock.try_lock().map_err(std::io::Error::from).is_err() {
            break;
        }
        drop(lock);
        assert!(
            std::time::Instant::now() < deadline,
            "worker did not acquire ownership"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(lease);
    receive.recv_timeout(Duration::from_secs(5)).unwrap()?;
    thread.join().unwrap();
    assert!(active_roots(&cache)?.is_empty());
    Ok(())
}

#[test]
fn cache_identity_shares_worktrees_and_isolates_clones_and_overrides() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let repository = directory.path().join("repository");
    let worktree = directory.path().join("worktree");
    let clone = directory.path().join("clone");
    fs::create_dir(&repository)?;
    worker_fixture_git(&repository, &["init".as_ref(), "-q".as_ref()])?;
    worker_fixture_git(
        &repository,
        &[
            "commit".as_ref(),
            "--allow-empty".as_ref(),
            "-qm".as_ref(),
            "root".as_ref(),
        ],
    )?;
    worker_fixture_git(
        &repository,
        &[
            "worktree".as_ref(),
            "add".as_ref(),
            "--detach".as_ref(),
            worktree.as_os_str(),
        ],
    )?;
    worker_fixture_git(
        directory.path(),
        &[
            "clone".as_ref(),
            "-q".as_ref(),
            repository.as_os_str(),
            clone.as_os_str(),
        ],
    )?;
    let shared = directory.path().join("shared");
    let live = directory.path().join("live");
    let canonical = resolve_cache(&repository, None, Some(&shared))?;
    assert_eq!(canonical, resolve_cache(&worktree, None, Some(&shared))?);
    assert_ne!(canonical, resolve_cache(&clone, None, Some(&shared))?);
    assert_eq!(
        canonical,
        resolve_cache(&repository, Some(&live), Some(&shared))?
    );
    assert!(resolve_cache(&repository, Some(&live), None)?.starts_with(live.join("history")));
    Ok(())
}

fn worker_fixture_git(root: &Path, arguments: &[&std::ffi::OsStr]) -> Result<()> {
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Worker Test",
            "-c",
            "user.email=worker@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(arguments)
        .output()?;
    if !output.status.success() {
        return Err(HistoryError::msg(format!(
            "fixture Git failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(())
}

#[test]
fn worker_finishes_a_scheduled_tip_after_head_moves() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let root = directory.path().join("repository");
    let cache = directory.path().join("cache");
    fs::create_dir(&root)?;
    worker_fixture_git(&root, &["init".as_ref(), "-q".as_ref()])?;
    worker_fixture_git(
        &root,
        &[
            "commit".as_ref(),
            "--allow-empty".as_ref(),
            "-qm".as_ref(),
            "before".as_ref(),
        ],
    )?;
    let captured = History::open(&root, &cache)?;
    captured.schedule()?;
    worker_fixture_git(
        &root,
        &[
            "commit".as_ref(),
            "--allow-empty".as_ref(),
            "-qm".as_ref(),
            "after".as_ref(),
        ],
    )?;
    assert_ne!(captured.tip, History::open(&root, &cache)?.tip);
    let lease = register(&root, &cache)?;
    let worker_cache = cache.clone();
    let (finished, receive) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let _ = finished.send(serve(&worker_cache));
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    while captured.status()?["complete"] != true {
        assert!(
            std::time::Instant::now() < deadline,
            "worker abandoned scheduled captured tip"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // With every tip complete the worker keeps polling but writes nothing.
    let observer = History::open(&root, &cache)?.conn;
    let data_version =
        || -> Result<i64> { Ok(observer.query_row("PRAGMA data_version", [], |row| row.get(0))?) };
    std::thread::sleep(2 * POLL_INTERVAL);
    let idle = (data_version()?, status_changes(&cache)?);
    std::thread::sleep(2 * POLL_INTERVAL + Duration::from_millis(500));
    assert_eq!((data_version()?, status_changes(&cache)?), idle);
    drop(lease);
    receive.recv_timeout(Duration::from_secs(5)).unwrap()?;
    thread.join().unwrap();
    assert_eq!(captured.status()?["visited"], 1);
    Ok(())
}

/// When one file or directory last changed status.
#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
struct StatusChange {
    path: PathBuf,
    seconds: i64,
    nanoseconds: i64,
}

/// Every file and directory at or below `path`, in path order.
fn status_changes(path: &Path) -> Result<Vec<StatusChange>> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(path)?;
    let mut changes = vec![StatusChange {
        path: path.to_owned(),
        seconds: metadata.ctime(),
        nanoseconds: metadata.ctime_nsec(),
    }];
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            changes.extend(status_changes(&entry?.path())?);
        }
    }
    changes.sort_unstable();
    Ok(changes)
}
