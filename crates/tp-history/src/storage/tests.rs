use super::view_lifecycle::{VIEW_RENEWAL_SECONDS, VIEW_RETENTION_SECONDS};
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
    let status = history.index().unwrap();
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
    let history = full_history(root.path(), cache.path(), tp_index::results::now());
    assert!(history.schedule().unwrap_err().is_resource_limited());
    let views: i64 = history
        .conn
        .query_row("SELECT count(*) FROM views", [], |row| row.get(0))
        .unwrap();
    assert_eq!(views, 200);
}

/// Commits other connections made since the last call, as SQLite counts them.
fn data_version(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA data_version", [], |row| row.get(0))
        .unwrap()
}

fn set_updated(history: &History, updated: i64) {
    history
        .conn
        .execute("UPDATE views SET updated=?1", [updated])
        .unwrap();
}

#[test]
fn a_view_in_use_is_renewed_daily_and_otherwise_not_written() {
    let (root, cache) = repository();
    let mut history = History::open(root.path(), cache.path()).unwrap();
    history.index().unwrap();
    let observer = History::open(root.path(), cache.path()).unwrap().conn;
    let before = data_version(&observer);
    history.schedule().unwrap();
    history.index().unwrap();
    assert_eq!(data_version(&observer), before);
    let now = tp_index::results::now();
    for age in [VIEW_RENEWAL_SECONDS + 1, VIEW_RETENTION_SECONDS + 1] {
        set_updated(&history, now - age);
        history.schedule().unwrap();
        let (updated, complete): (i64, bool) = history
            .conn
            .query_row("SELECT updated,complete FROM views", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert!(updated >= now, "{age}");
        assert!(complete, "the view was renewed, not rebuilt");
    }
}

#[test]
fn a_repeated_failure_is_recorded_once_and_lets_the_view_expire() {
    let (root, cache) = repository();
    let mut history = History::open(root.path(), cache.path()).unwrap();
    history.tip = GitOid::parse(&"1".repeat(40)).unwrap();
    history.schedule().unwrap();
    let missing = history.tip.clone();
    assert!(!history.advance_pending(&missing).unwrap());
    assert_eq!(history.status().unwrap()["failure"], "unavailable");
    let observer = History::open(root.path(), cache.path()).unwrap().conn;
    let before = data_version(&observer);
    assert!(!history.advance_pending(&missing).unwrap());
    assert_eq!(data_version(&observer), before);
    assert!(
        history
            .next_pending(|tip| *tip == missing)
            .unwrap()
            .is_none()
    );
    assert_eq!(history.next_pending(|_| false).unwrap(), Some(missing));
}
