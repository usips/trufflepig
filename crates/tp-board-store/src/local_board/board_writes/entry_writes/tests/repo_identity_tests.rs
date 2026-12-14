use super::*;
use crate::repo_identity::tests::FixtureRegistration;

#[test]
fn common_directory_keeps_plan_links_when_root_set_extends() {
    let fixture = tp_test_support::GitFixture::new();
    fixture.commit("original root");
    let original = fixture.registration();
    let path = fixture.directory.path().join("board.sqlite3");
    let mut board = LocalBoard::open_path(&path, Duration::from_secs(120)).unwrap();
    let actor = BoardActor::new(
        "fixture",
        "fixture-host",
        HarnessLabel::parse("human").unwrap(),
        "repo-extend",
    )
    .unwrap();
    let reply = board
        .handle(&BoardRequest::new(
            actor.clone(),
            BoardOp::New {
                title: PlanTitle::new("Extend").unwrap(),
                body: PlanText::new("Extend").unwrap(),
                repo_key: None,
            },
        ))
        .unwrap();
    let BoardResult::Change(change) = reply.result else {
        panic!("plan result")
    };
    let plan = change.plan.unwrap();
    board
        .handle(&BoardRequest::new(
            actor.clone(),
            BoardOp::RegisterRepo {
                registration: Box::new(original.clone()),
            },
        ))
        .unwrap();
    let link = board
        .handle(&BoardRequest::new(
            actor.clone(),
            BoardOp::LinkCommits {
                commits: vec![LinkedCommit {
                    repo_key: original.repo_key.clone(),
                    oid: original.root_commits[0].clone(),
                    subject: "original root".into(),
                    committed_at: 1,
                    author: "Fixture <fixture@example.test>".into(),
                    coauthors: Vec::new(),
                    files: 0,
                    insertions: 0,
                    deletions: 0,
                    plans: vec![CommitPlanLink {
                        plan_id: plan,
                        task_ordinal: None,
                    }],
                    worker_refs: Vec::new(),
                    claim_links: Vec::new(),
                }],
            },
        ))
        .unwrap();
    assert!(matches!(
        link.result,
        BoardResult::CommitsLinked(ref linked) if linked.inserted == 1
    ));
    fixture.git(&["switch", "--orphan", "new-root"]);
    fixture.commit("additional root");
    let extended = fixture.registration();
    assert_eq!(extended.root_commits.len(), 2);
    let reply = board
        .handle(&BoardRequest::new(
            actor,
            BoardOp::RegisterRepo {
                registration: Box::new(extended),
            },
        ))
        .unwrap();
    let BoardResult::Registered(registration) = reply.result else {
        panic!("registration result")
    };
    assert_eq!(registration.repo_key, original.repo_key);
    assert_eq!(
        board
            .conn
            .query_row(
                "SELECT COUNT(*) FROM plan_repos WHERE repo_key=?1",
                [original.repo_key.as_str()],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

#[test]
fn common_directory_keeps_identity_when_fetch_extends_root_set() {
    let fixture = tp_test_support::GitFixture::new();
    fixture.commit("original root");
    let original = fixture.registration();
    let foreign = tp_test_support::GitFixture::new();
    foreign.commit("foreign root");
    let path = fixture.directory.path().join("board.sqlite3");
    let mut board = LocalBoard::open_path(&path, Duration::from_secs(120)).unwrap();
    let actor = BoardActor::new(
        "fixture",
        "fixture-host",
        HarnessLabel::parse("human").unwrap(),
        "repo-fetch",
    )
    .unwrap();
    board
        .handle(&BoardRequest::new(
            actor.clone(),
            BoardOp::RegisterRepo {
                registration: Box::new(original.clone()),
            },
        ))
        .unwrap();
    fixture.git(&[
        "fetch",
        "--quiet",
        foreign.root.to_str().unwrap(),
        "main:refs/remotes/foreign/main",
    ]);
    let extended = fixture.registration();
    assert_eq!(extended.root_commits.len(), 2);
    assert_ne!(extended.repo_key, original.repo_key);
    let reply = board
        .handle(&BoardRequest::new(
            actor,
            BoardOp::RegisterRepo {
                registration: Box::new(extended),
            },
        ))
        .unwrap();
    let BoardResult::Registered(registration) = reply.result else {
        panic!("registration result")
    };
    assert_eq!(registration.repo_key, original.repo_key);
}

#[test]
fn common_directory_keeps_first_identity_when_root_set_expands() {
    let fixture = tp_test_support::GitFixture::new();
    fixture.commit("original root");
    let first = fixture.registration();
    let path = fixture.directory.path().join("board.sqlite3");
    let mut board = LocalBoard::open_path(&path, Duration::from_secs(120)).unwrap();
    let actor = BoardActor::new(
        "fixture",
        "fixture-host",
        HarnessLabel::parse("human").unwrap(),
        "repo-roots",
    )
    .unwrap();
    board
        .handle(&BoardRequest::new(
            actor.clone(),
            BoardOp::RegisterRepo {
                registration: Box::new(first.clone()),
            },
        ))
        .unwrap();
    fixture.git(&["switch", "--orphan", "new-root"]);
    fixture.commit("additional root");
    let orphan = fixture.registration();
    let reply = board
        .handle(&BoardRequest::new(
            actor.clone(),
            BoardOp::RegisterRepo {
                registration: Box::new(orphan),
            },
        ))
        .unwrap();
    let BoardResult::Registered(orphan) = reply.result else {
        panic!("registration result")
    };
    assert_eq!(orphan.repo_key, first.repo_key);
    fixture.git(&["merge", "--allow-unrelated-histories", "--no-edit", "main"]);
    let expanded = fixture.registration();
    assert_ne!(expanded.repo_key, first.repo_key);
    let reply = board
        .handle(&BoardRequest::new(
            actor.clone(),
            BoardOp::RegisterRepo {
                registration: Box::new(expanded),
            },
        ))
        .unwrap();
    let BoardResult::Registered(registration) = reply.result else {
        panic!("registration result")
    };
    assert_eq!(registration.repo_key, first.repo_key);
    let mut conflicting = fixture.registration();
    let configured = conflicting.repo_key.clone();
    conflicting.origin_override = Some(configured.clone());
    let error = board
        .handle(&BoardRequest::new(
            actor.clone(),
            BoardOp::RegisterRepo {
                registration: Box::new(conflicting),
            },
        ))
        .unwrap_err();
    assert!(error.message.contains(configured.as_str()));
    assert!(error.message.contains(first.repo_key.as_str()));
    fixture.git(&["switch", "main"]);
    let restored = fixture.registration();
    let reply = board
        .handle(&BoardRequest::new(
            actor,
            BoardOp::RegisterRepo {
                registration: Box::new(restored),
            },
        ))
        .unwrap();
    let BoardResult::Registered(restored) = reply.result else {
        panic!("registration result")
    };
    assert_eq!(restored.repo_key, first.repo_key);
    assert_eq!(restored.root_commits, first.root_commits);
    assert_eq!(
        board
            .conn
            .query_row("SELECT COUNT(*) FROM repo_paths", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}
