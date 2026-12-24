//! A backlog drains in bounded steps, and stored links are the only progress record.
use super::*;
use crate::board_git::commit_ingest::commit_link_pass::LINKS_PER_PASS;
use std::io::Write;
use std::process::{Command, Stdio};

/// Replaces `main` with `count` linked commits, oldest first.
fn import_linked_commits(fixture: &GitFixture, count: usize) {
    let message = linked_message("bulk linked");
    let mut stream = Vec::new();
    for ordinal in 0..count {
        writeln!(
            stream,
            "commit refs/heads/main\ncommitter Fixture <fixture@example.test> {} +0000\ndata {}\n{}\n",
            1_700_000_000 + ordinal,
            message.len(),
            message
        )
        .unwrap();
    }
    let mut child = Command::new("git")
        .current_dir(&fixture.root)
        .args(["fast-import", "--quiet", "--force"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&stream).unwrap();
    assert!(child.wait().unwrap().success());
}

fn pass(
    ingestor: &mut RepoIngestor,
    backend: &mut TestBackend,
    target: &RepoScanTarget,
) -> IngestReport {
    ingestor
        .ingest(
            backend,
            &actor(),
            std::slice::from_ref(target),
            Duration::from_secs(20),
        )
        .unwrap()
}

fn linked_oids(backend: &TestBackend) -> BTreeSet<GitOid> {
    backend
        .linked
        .iter()
        .map(|commit| commit.oid.clone())
        .collect()
}

#[test]
fn a_backlog_larger_than_the_old_scan_limit_drains_and_then_costs_nothing() {
    let fixture = GitFixture::new();
    let total = COMMIT_LIMIT + 150;
    import_linked_commits(&fixture, total);
    let target = target(&fixture);
    let mut ingestor = RepoIngestor::default();
    let mut backend = TestBackend::default();

    let first = pass(&mut ingestor, &mut backend, &target);
    assert_eq!(first.inserted, LINKS_PER_PASS as u64);
    assert!(
        first.errors[0].contains("left for later passes"),
        "{:?}",
        first.errors
    );
    assert!(backend.scan_errors[0].is_some());
    let newest = fixture.git(&["rev-parse", "main"]);
    assert_eq!(
        backend.linked[0].oid.to_string(),
        newest.trim(),
        "newest first"
    );

    let mut passes = 1;
    while backend.linked.len() < total {
        let before = backend.linked.len();
        pass(&mut ingestor, &mut backend, &target);
        assert!(backend.linked.len() > before, "every pass makes progress");
        assert!(backend.linked.len() - before <= LINKS_PER_PASS);
        passes += 1;
    }
    assert!(passes >= total.div_ceil(LINKS_PER_PASS));
    assert_eq!(backend.scan_errors.last(), Some(&None));
    assert_eq!(linked_oids(&backend).len(), total);
    assert_eq!(backend.requests, total, "no commit is written twice");

    let reads = backend.gap_reads.get();
    let scans = backend.scan_errors.len();
    let idle = pass(&mut ingestor, &mut backend, &target);
    assert_eq!((idle.skipped, idle.scanned), (1, 0));
    assert_eq!(
        (
            backend.gap_reads.get(),
            backend.scan_errors.len(),
            backend.requests
        ),
        (reads, scans, total),
        "an unmoved repository neither reads links nor writes"
    );
}

#[test]
fn listing_pages_cover_every_plan_commit_once() {
    let fixture = GitFixture::new();
    import_linked_commits(&fixture, 10);
    let registration = fixture.registration();
    let deadline = Instant::now() + Duration::from_secs(20);
    let tips = collect_tips(&registration, deadline).unwrap();
    for page in [3, 5, 10, 11] {
        let scan = list_plan_commits(&registration, &tips, 1_700_000_000, page, deadline).unwrap();
        let oids: BTreeSet<_> = scan
            .records
            .iter()
            .map(|record| &record.commit.oid)
            .collect();
        assert_eq!((scan.records.len(), oids.len()), (10, 10), "page {page}");
    }
}

#[test]
fn a_pass_interrupted_by_a_failure_or_a_restart_resumes_without_repeating() {
    let fixture = GitFixture::new();
    import_linked_commits(&fixture, 30);
    let target = target(&fixture);
    let mut backend = TestBackend::default();
    pass(&mut RepoIngestor::default(), &mut backend, &target);
    assert_eq!(backend.requests, 30);
    fixture.commit(&linked_message("newer"));
    fixture.commit(&linked_message("newest"));

    backend.fail_next_link = true;
    let mut ingestor = RepoIngestor::default();
    let failed = pass(&mut ingestor, &mut backend, &target);
    assert_eq!(failed.errors.len(), 1);
    assert_eq!(backend.linked.len(), 30);

    // A new ingestor stands for a restarted router: it holds no progress.
    let resumed = pass(&mut RepoIngestor::default(), &mut backend, &target);
    assert!(resumed.errors.is_empty(), "{:?}", resumed.errors);
    assert_eq!(resumed.inserted, 2);
    assert_eq!(backend.linked.len(), 32);
    assert_eq!(linked_oids(&backend).len(), 32);
}

#[test]
fn a_rewritten_branch_links_its_new_commits_and_drops_unlinked_old_ones() {
    let fixture = GitFixture::new();
    import_linked_commits(&fixture, LINKS_PER_PASS + 20);
    let target = target(&fixture);
    let mut ingestor = RepoIngestor::default();
    let mut backend = TestBackend::default();
    pass(&mut ingestor, &mut backend, &target);
    let before = linked_oids(&backend);
    assert_eq!(before.len(), LINKS_PER_PASS);

    // The 20 oldest commits were still waiting when the branch was replaced.
    fixture.git(&["checkout", "--quiet", "--orphan", "rewritten"]);
    let rewritten = fixture.commit(&linked_message("rewritten"));
    fixture.git(&["branch", "--quiet", "-D", "main"]);
    let report = pass(&mut ingestor, &mut backend, &target);

    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let after = linked_oids(&backend);
    assert!(after.is_superset(&before), "links of old commits stay");
    assert_eq!(&after - &before, BTreeSet::from([rewritten]));
}

#[test]
fn a_deleted_worktree_keeps_its_links_and_does_not_block_the_repository() {
    let fixture = GitFixture::new();
    let root = fixture.commit("root");
    let worktree = fixture.directory.path().join("linked");
    let path = worktree.to_str().unwrap();
    let root_hex = root.to_hex();
    fixture.git(&[
        "worktree",
        "add",
        "--quiet",
        "--detach",
        path,
        root_hex.as_str(),
    ]);
    let message = linked_message("detached work");
    fixture.git_in(
        &worktree,
        &["commit", "--quiet", "--allow-empty", "-m", &message],
    );
    let detached = GitOid::parse(fixture.git_in(&worktree, &["rev-parse", "HEAD"]).trim()).unwrap();
    let target = target(&fixture);
    let mut ingestor = RepoIngestor::default();
    let mut backend = TestBackend::default();
    pass(&mut ingestor, &mut backend, &target);
    assert_eq!(linked_oids(&backend), BTreeSet::from([detached.clone()]));

    // Removed without `git worktree remove`, as an interrupted cleanup leaves it.
    std::fs::remove_dir_all(&worktree).unwrap();
    std::fs::remove_dir_all(target.registration.common_dir.join("worktrees")).unwrap();
    let later = fixture.commit(&linked_message("later"));
    let report = pass(&mut ingestor, &mut backend, &target);

    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(linked_oids(&backend), BTreeSet::from([detached, later]));
    assert_eq!(pass(&mut ingestor, &mut backend, &target).skipped, 1);
}

#[test]
fn a_shallow_clone_finishes_at_its_boundary_and_continues_once_deepened() {
    let origin = GitFixture::new();
    import_linked_commits(&origin, 12);
    let clone = origin.directory.path().join("shallow");
    let url = format!("file://{}", origin.root.display());
    origin.git(&[
        "clone",
        "--quiet",
        "--depth",
        "4",
        &url,
        clone.to_str().unwrap(),
    ]);
    let mut target = target(&origin);
    target.registration.common_dir = clone.join(".git").canonicalize().unwrap();
    let mut ingestor = RepoIngestor::default();
    let mut backend = TestBackend::default();

    let shallow = pass(&mut ingestor, &mut backend, &target);
    assert!(shallow.errors.is_empty(), "{:?}", shallow.errors);
    assert_eq!(linked_oids(&backend).len(), 4);
    assert_eq!(pass(&mut ingestor, &mut backend, &target).skipped, 1);

    // Deepening moves no ref, so only the boundary tells that more is reachable.
    origin.git_in(&clone, &["fetch", "--quiet", "--unshallow"]);
    pass(&mut ingestor, &mut backend, &target);
    assert_eq!(linked_oids(&backend).len(), 12);
    assert_eq!(backend.requests, 12);
}

#[test]
fn a_refused_commit_is_not_sent_again_while_the_plans_stay() {
    let fixture = GitFixture::new();
    let refused = fixture.commit(&linked_message("refused"));
    let mut target = target(&fixture);
    let mut backend = TestBackend {
        rejected_oids: BTreeSet::from([refused]),
        ..TestBackend::default()
    };
    let mut ingestor = RepoIngestor::default();
    pass(&mut ingestor, &mut backend, &target);
    fixture.commit(&linked_message("accepted"));
    let second = pass(&mut ingestor, &mut backend, &target);
    assert_eq!(backend.requests, 2);
    assert!(second.errors.iter().any(|error| error.contains("rejected")));

    backend.rejected_oids.clear();
    target.plans.push(PlanId::new(8).unwrap());
    pass(&mut ingestor, &mut backend, &target);
    assert_eq!(backend.linked.len(), 2);
}

#[test]
fn unreadable_statistics_blank_their_chunk_and_not_the_commits_before_it() {
    let fixture = GitFixture::new();
    let mut oids = Vec::new();
    for index in 0..25 {
        std::fs::write(fixture.root.join("source.txt"), format!("{index}\n")).unwrap();
        fixture.git(&["add", "source.txt"]);
        oids.push(fixture.commit(&linked_message("counted")));
    }
    // Breaks the diffs of the third and fourth oldest commits, in the last chunk.
    let tree = fixture.git(&["rev-parse", &format!("{}^{{tree}}", oids[2])]);
    let tree = tree.trim();
    let objects = target(&fixture).registration.common_dir.join("objects");
    std::fs::remove_file(objects.join(&tree[..2]).join(&tree[2..])).unwrap();
    let mut backend = TestBackend::default();
    let report = pass(
        &mut RepoIngestor::default(),
        &mut backend,
        &target(&fixture),
    );

    assert_eq!(backend.linked.len(), 25);
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("statistics unavailable"))
    );
    let counted = backend
        .linked
        .iter()
        .filter(|commit| commit.files == 1)
        .count();
    assert_eq!(counted, 20, "both full chunks keep their counts");
}
