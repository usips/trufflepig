use super::*;
use crate::MAX_DATABASE_BYTES;

/// The capacity check keeps this much below the limit free.
const HEADROOM: u64 = 8 * 1024 * 1024;

fn repository() -> (tempfile::TempDir, tempfile::TempDir) {
    let root = tp_test_support::scratch_dir();
    for args in [
        &["init", "-q"][..],
        &["commit", "-q", "--allow-empty", "-m", "root"],
    ] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(root.path())
            .args(["-c", "user.name=Test", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgSign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }
    (root, tp_test_support::scratch_dir())
}

/// Opens a history whose views, last renewed at `updated`, exceed its capacity.
fn full_history(root: &std::path::Path, cache: &std::path::Path, updated: i64) -> History {
    let mut history = History::open(root, cache).unwrap();
    history.max_database_bytes = HEADROOM + 256 * 1024;
    for index in 0..200 {
        history
            .conn
            .execute(
                "INSERT INTO views(tip,cutoff,created,updated,complete,failure) VALUES(?1,0,0,?2,1,?3)",
                params![format!("{index:040x}"), updated, "x".repeat(4000)],
            )
            .unwrap();
    }
    history
}

#[test]
fn a_database_full_of_expired_views_accepts_the_next_view() {
    let (root, cache) = repository();
    let expired = tp_index::results::now() - VIEW_RETENTION_SECONDS - 1;
    let mut history = full_history(root.path(), cache.path(), expired);
    assert!(capacity(&history).unwrap_err().is_resource_limited());
    let status = history.index_pending().unwrap();
    assert_eq!(status["complete"], true, "{status}");
    assert_eq!(status["visited"], 1);
    let views: i64 = history
        .conn
        .query_row("SELECT count(*) FROM views", [], |row| row.get(0))
        .unwrap();
    assert_eq!(views, 1);
    assert_eq!(
        History::open(root.path(), cache.path())
            .unwrap()
            .max_database_bytes,
        MAX_DATABASE_BYTES
    );
}

#[test]
fn current_views_are_kept_when_the_database_is_full() {
    let (root, cache) = repository();
    let mut history = full_history(root.path(), cache.path(), tp_index::results::now());
    assert!(history.index_pending().unwrap_err().is_resource_limited());
    let views: i64 = history
        .conn
        .query_row("SELECT count(*) FROM views", [], |row| row.get(0))
        .unwrap();
    assert_eq!(views, 200);
}
