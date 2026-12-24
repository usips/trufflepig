//! `commit_link_gaps` must name exactly the commits a link write would change.
use super::commit_unlink_tests::unlink_request;
use super::*;
use tp_kernel::identity::GitOid;

/// Every stored link and commit snapshot, in a comparable form.
fn stored_rows(board: &LocalBoard) -> Vec<String> {
    let mut rows = Vec::new();
    for sql in [
        "SELECT 'commit '||oid||' '||worker_refs_json FROM commits ORDER BY 1",
        "SELECT 'plan '||oid||' '||plan_id||' '||entry_id||' '||source FROM commit_plans ORDER BY 1",
        "SELECT 'task '||oid||' '||plan_id||' '||task_ordinal||' '||source FROM commit_tasks ORDER BY 1",
        "SELECT 'events '||count(*) FROM events",
    ] {
        let mut statement = board.conn.prepare(sql).unwrap();
        let found = statement.query_map([], |row| row.get(0)).unwrap();
        rows.extend(found.map(|row| row.unwrap()));
    }
    rows
}

fn link(board: &mut LocalBoard, commit: &LinkedCommit) -> CommitLinkResult {
    let request = BoardRequest::system(
        BoardActor::system("fixture", "fixture-host").unwrap(),
        BoardOp::LinkCommits {
            commits: vec![commit.clone()],
        },
    )
    .with_system_origin("ingest")
    .unwrap();
    let BoardResult::CommitsLinked(result) = board.handle(&request).unwrap().result else {
        panic!("link result")
    };
    *result
}

#[test]
fn gaps_name_exactly_the_commits_a_link_write_changes() {
    let directory = tp_test_support::scratch("board-gaps-");
    let path = directory.path().join("board.sqlite3");
    let mut board = LocalBoard::open_path(&path, Duration::from_secs(120)).unwrap();
    let (owner, task) = manual_link_plan(&mut board);
    let plan = task.plan;
    let second = BoardOp::TaskCreate {
        plan,
        title: PlanTitle::new("second").unwrap(),
        to: None,
        section: None,
    };
    board
        .handle(&BoardRequest::new(owner.clone(), second))
        .unwrap();
    let absent = PlanId::new(plan.get() + 50).unwrap();
    let plan_link = |plan_id, task_ordinal| CommitPlanLink {
        plan_id,
        task_ordinal,
    };
    let worker = WorkerAddress::parse(&format!("{task}/nobody")).unwrap();
    let shapes = [
        vec![plan_link(plan, None)],
        vec![plan_link(plan, Some(1))],
        vec![plan_link(plan, Some(1)), plan_link(plan, Some(2))],
        vec![plan_link(plan, Some(99))],
        vec![plan_link(plan, Some(2)), plan_link(plan, Some(99))],
        vec![plan_link(absent, None)],
        vec![plan_link(absent, Some(1)), plan_link(plan, Some(2))],
    ];
    let mut commits: Vec<LinkedCommit> = Vec::new();
    for (index, plans) in shapes.into_iter().enumerate() {
        for with_worker in [false, true] {
            let digit = char::from_digit(index as u32 + 1, 16).unwrap();
            let oid = format!(
                "{}{}",
                if with_worker { "e" } else { "a" },
                digit.to_string().repeat(39)
            );
            commits.push(LinkedCommit {
                oid: GitOid::parse(&oid).unwrap(),
                plans: plans.clone(),
                worker_refs: with_worker.then(|| worker.clone()).into_iter().collect(),
                ..manual_link_resolution()
            });
        }
    }
    // The commit the unlink request below names.
    commits.push(LinkedCommit {
        plans: vec![plan_link(plan, Some(1))],
        ..manual_link_resolution()
    });
    let repo_key = commits[0].repo_key.clone();

    let gaps = board.commit_link_gaps(&repo_key, &commits).unwrap();
    let mut written = CommitLinkResult::default();
    for commit in &commits {
        let before = stored_rows(&board);
        let result = link(&mut board, commit);
        assert_eq!(
            stored_rows(&board) != before,
            gaps.linkable.contains(&commit.oid),
            "{:?} {:?}",
            commit.plans,
            commit.worker_refs
        );
        written.unknown_plans.extend(result.unknown_plans);
        written.unknown_tasks.extend(result.unknown_tasks);
    }
    written.unknown_plans.sort_unstable();
    written.unknown_plans.dedup();
    written.unknown_tasks.sort_unstable();
    written.unknown_tasks.dedup();
    assert_eq!(gaps.unknown.unknown_plans, written.unknown_plans);
    assert_eq!(gaps.unknown.unknown_tasks, written.unknown_tasks);
    assert_eq!(gaps.unknown.unknown_workers, std::slice::from_ref(&worker));

    let settled = board.commit_link_gaps(&repo_key, &commits).unwrap();
    assert!(settled.linkable.is_empty(), "{:?}", settled.linkable);

    // An unlink receipt keeps its commit out of later scans.
    board.handle(&unlink_request(owner, task)).unwrap();
    let after = board.commit_link_gaps(&repo_key, &commits).unwrap();
    assert!(after.linkable.is_empty(), "{:?}", after.linkable);

    // A worker reference seen only by a later scan still completes the snapshot.
    let mut late = commits[0].clone();
    late.worker_refs = vec![worker];
    let late_gaps = board.commit_link_gaps(&repo_key, &[late.clone()]).unwrap();
    assert!(late_gaps.linkable.contains(&late.oid));
    link(&mut board, &late);
    let done = board.commit_link_gaps(&repo_key, &[late]).unwrap();
    assert!(done.linkable.is_empty());
}
