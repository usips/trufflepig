//! Derived views against Git's own first-parent walk.
use super::*;
use crate::{History, MAX_COMMITS};
use serde_json::Value;
use std::{path::Path, process::Command};

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=Chain Test"])
        .args(["-c", "user.email=chain@example.invalid"])
        .args(["-c", "commit.gpgSign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn empty_commit(root: &Path, message: &str) -> String {
    git(root, &["commit", "-q", "--allow-empty", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn repository() -> tempfile::TempDir {
    let root = tp_test_support::scratch_dir();
    git(root.path(), &["init", "-q", "-b", "main"]);
    root
}

/// Appends `count` commits cheaply and moves HEAD to the last one.
fn extend(root: &Path, count: usize) -> String {
    let tree = git(root, &["rev-parse", "HEAD^{tree}"]);
    let mut parent = git(root, &["rev-parse", "HEAD"]);
    for index in 0..count {
        let message = format!("extend {index}");
        parent = git(root, &["commit-tree", &tree, "-p", &parent, "-m", &message]);
    }
    git(root, &["reset", "-q", "--hard", &parent]);
    parent
}

/// Indexes HEAD to completion and returns its status and the batches it took.
fn complete(root: &Path, cache: &Path) -> (Value, usize) {
    for batches in 1..20 {
        let status = History::open(root, cache).unwrap().index().unwrap();
        assert!(status["failure"].is_null(), "{status}");
        if status["complete"] == true {
            return (status, batches);
        }
    }
    panic!("view never completed");
}

/// Asserts that HEAD's view holds exactly the commits, order, and eligibility that
/// Git's first-parent walk yields.
fn assert_matches_git(root: &Path, cache: &Path) {
    let history = History::open(root, cache).unwrap();
    let tip = history.tip.to_hex();
    let cutoff: i64 = history
        .conn
        .query_row(
            "SELECT cutoff FROM views WHERE tip=?1",
            [tip.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    let expected: Vec<(String, bool)> = git(
        root,
        &["log", "--first-parent", "--format=%H %ct", tip.as_str()],
    )
    .lines()
    .map(|line| {
        let (oid, time) = line.split_once(' ').unwrap();
        (oid.to_owned(), time.parse::<i64>().unwrap() >= cutoff)
    })
    .collect();
    let view = view_commits(&history.conn, tip.as_str(), None, MAX_COMMITS)
        .unwrap()
        .unwrap();
    let actual: Vec<(String, bool)> = view
        .iter()
        .map(|commit| (commit.oid.clone(), commit.eligible))
        .collect();
    assert_eq!(actual, expected);
    for (depth, commit) in view.iter().enumerate() {
        let rest = view_commits(&history.conn, tip.as_str(), Some(&commit.oid), MAX_COMMITS)
            .unwrap()
            .unwrap();
        assert_eq!(rest, view[depth..]);
    }
}

#[test]
fn merges_follow_only_the_first_parent() {
    let (root, cache) = (repository(), tp_test_support::scratch_dir());
    let root = root.path();
    empty_commit(root, "root");
    git(root, &["checkout", "-qb", "side"]);
    let side = empty_commit(root, "side");
    git(root, &["checkout", "-q", "main"]);
    empty_commit(root, "main");
    git(root, &["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    let old = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=Chain Test"])
        .args(["-c", "user.email=chain@example.invalid"])
        .args(["commit", "-q", "--allow-empty", "-m", "old"])
        .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
        .status()
        .unwrap();
    assert!(old.success());
    empty_commit(root, "tip");
    let (status, _) = complete(root, cache.path());
    assert_eq!(status["visited"], 5);
    assert_eq!(status["coverage"], "root");
    assert_matches_git(root, cache.path());
    // The merged side is a recorded view of its own but not part of main's.
    git(root, &["checkout", "-q", "side"]);
    complete(root, cache.path());
    assert_matches_git(root, cache.path());
    git(root, &["checkout", "-q", "main"]);
    let history = History::open(root, cache.path()).unwrap();
    let outside =
        view_commits(&history.conn, history.tip.to_hex().as_str(), Some(&side), 1).unwrap();
    assert!(outside.is_none());
}

#[test]
fn rewritten_and_extended_tips_reuse_recorded_ancestors() {
    let (root, cache) = (repository(), tp_test_support::scratch_dir());
    let root = root.path();
    empty_commit(root, "root");
    let base = extend(root, 300);
    let (_, batches) = complete(root, cache.path());
    assert_eq!(batches, 3);
    empty_commit(root, "original");
    let (status, batches) = complete(root, cache.path());
    assert_eq!((&status["visited"], batches), (&302.into(), 2));
    assert_matches_git(root, cache.path());
    git(
        root,
        &[
            "commit",
            "-q",
            "--amend",
            "--allow-empty",
            "-m",
            "rewritten",
        ],
    );
    complete(root, cache.path());
    assert_matches_git(root, cache.path());
    // Rewinding to a recorded ancestor needs no walk at all.
    git(root, &["reset", "-q", "--hard", &format!("{base}~5")]);
    let (status, batches) = complete(root, cache.path());
    assert_eq!((&status["visited"], batches), (&296.into(), 1));
    assert_matches_git(root, cache.path());
}

#[test]
fn interrupted_walk_resumes_while_another_tip_advances() {
    let (root, cache) = (repository(), tp_test_support::scratch_dir());
    let root = root.path();
    empty_commit(root, "root");
    let tip = extend(root, 400);
    let status = History::open(root, cache.path()).unwrap().index().unwrap();
    assert_eq!(status["visited"], 128);
    assert_eq!(status["coverage"], "indexing");
    // A second tip records commits the interrupted view has not reached.
    git(root, &["reset", "-q", "--hard", "HEAD~200"]);
    let status = History::open(root, cache.path()).unwrap().index().unwrap();
    assert_eq!(status["complete"], false);
    git(root, &["reset", "-q", "--hard", &tip]);
    let (status, _) = complete(root, cache.path());
    assert_eq!(status["visited"], 401);
    assert_matches_git(root, cache.path());
    git(root, &["reset", "-q", "--hard", "HEAD~200"]);
    complete(root, cache.path());
    assert_matches_git(root, cache.path());
}

#[test]
fn shallow_views_stop_at_the_boundary_and_deepened_tips_pass_it() {
    let (origin, cache) = (repository(), tp_test_support::scratch_dir());
    let origin = origin.path();
    empty_commit(origin, "root");
    extend(origin, 20);
    let clones = tp_test_support::scratch_dir();
    let clone = clones.path().join("shallow");
    let source = format!("file://{}", origin.display());
    git(
        clones.path(),
        &["clone", "-q", "--depth", "5", &source, "shallow"],
    );
    let (status, _) = complete(&clone, cache.path());
    assert_eq!(status["visited"], 5);
    assert_eq!(status["coverage"], "shallow_boundary");
    assert_matches_git(&clone, cache.path());
    // A new tip reuses the recorded commits and still reports the boundary.
    empty_commit(&clone, "local");
    let (status, _) = complete(&clone, cache.path());
    assert_eq!(status["visited"], 6);
    assert_eq!(status["coverage"], "shallow_boundary");
    assert_matches_git(&clone, cache.path());
    git(&clone, &["fetch", "-q", "--unshallow"]);
    empty_commit(&clone, "after deepening");
    let (status, _) = complete(&clone, cache.path());
    assert_eq!(status["visited"], 23);
    assert_eq!(status["coverage"], "root");
    assert_matches_git(&clone, cache.path());
}
