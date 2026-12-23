//! Plan commit windows against the full commit scan they replaced.
use super::*;

/// Commits chosen by testing every stored commit, in reply order.
fn scan_commits(conn: &Connection, plan: PlanId, start: i64, end: i64) -> Vec<LinkedCommit> {
    let mut statement = conn
        .prepare(&format!(
            "SELECT {COMMIT_COLUMNS} FROM commits c WHERE {PLAN_WINDOW} \
             ORDER BY c.committed_at,c.repo_key,c.oid"
        ))
        .unwrap();
    let mut rows = statement
        .query(params![sql_number(plan.get()), start, end])
        .unwrap();
    let mut commits = Vec::new();
    while let Some(row) = rows.next().unwrap() {
        commits.push(decode_commit(conn, row).unwrap());
    }
    commits
}

/// Compares bounded and unbounded reads for every plan and several windows;
/// returns the commits compared.
fn assert_windows_equal_scan(conn: &Connection) -> usize {
    let mut statement = conn.prepare("SELECT id FROM plans").unwrap();
    let plans: Vec<PlanId> = statement
        .query_map([], |row| row_number(row, 0))
        .unwrap()
        .map(|id| PlanId::new(id.unwrap()).unwrap())
        .collect();
    let middle: i64 = conn
        .query_row(
            "SELECT (min(committed_at)+max(committed_at))/2 FROM commits",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let mut compared = 0;
    for plan in plans {
        for [start, end] in [
            [i64::MIN, i64::MAX],
            [middle, i64::MAX],
            [i64::MIN, middle],
            [middle, middle - 1],
        ] {
            let expected = scan_commits(conn, plan, start, end);
            assert_eq!(
                linked_commits_all(conn, plan, start, end).unwrap(),
                expected
            );
            for limit in [1, 200] {
                let (commits, omitted) =
                    linked_commits_bounded(conn, plan, start, end, limit).unwrap();
                assert_eq!(commits, expected[..limit.min(expected.len())], "{plan}");
                assert_eq!(omitted, expected.len() - commits.len(), "{plan}");
            }
            compared += expected.len();
        }
    }
    compared
}

#[test]
fn plan_windows_equal_the_full_scan_and_start_from_the_plan() {
    let directory = tp_test_support::scratch("plan-commits-");
    let path = directory.path().join("board.sqlite3");
    let board =
        crate::local_board::LocalBoard::open_path(&path, std::time::Duration::from_secs(60))
            .unwrap();
    let conn = &board.conn;
    let key = "a".repeat(40);
    conn.execute_batch(
        "INSERT INTO actors VALUES(1,'josh','laptop','codex','s1');
         INSERT INTO plans(id,title,owner_user,head_revision,created_at)
 VALUES(1,'One','josh',1,1),(2,'Two','josh',1,1),(3,'Empty','josh',1,1);",
    )
    .unwrap();
    conn.execute("INSERT INTO repos(repo_key) VALUES(?1)", [&key])
        .unwrap();
    for number in 1..=30_i64 {
        let oid = format!("{number:040x}");
        conn.execute(
            "INSERT INTO commits(repo_key,oid,subject,committed_at,author,coauthors,files,insertions,deletions) VALUES(?1,?2,'subject',?3,'Fixture','[]',1,2,3)",
            params![key, oid, number / 4],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entries(id,plan_id,kind,body,actor_id,seq,created_at) VALUES(?1,1,'commit','commit',1,?1,1)",
            [number],
        )
        .unwrap();
        for plan in [1_i64, 2] {
            if number % (plan + 1) == 0 {
                conn.execute(
                    "INSERT INTO commit_plans(repo_key,oid,plan_id,entry_id) VALUES(?1,?2,?3,?4)",
                    params![key, oid, plan, number],
                )
                .unwrap();
            }
        }
    }
    assert!(assert_windows_equal_scan(conn) >= 50);

    let mut statement = conn
        .prepare(&format!(
            "EXPLAIN QUERY PLAN SELECT COUNT(*) FROM {PLAN_COMMITS}"
        ))
        .unwrap();
    let steps: Vec<String> = statement
        .query_map(params![1, 0, 9], |row| row.get(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        steps[0].contains("commit_plans_plan") && steps.iter().all(|step| !step.contains("SCAN")),
        "{steps:?}"
    );
}

/// Run against a copy: `TRUFFLEPIG_BOARD_COPY=copy.sqlite3 cargo test ... -- --ignored`.
#[test]
#[ignore = "needs TRUFFLEPIG_BOARD_COPY, a copy of a real board database"]
fn plan_windows_equal_the_full_scan_on_a_board_copy() {
    let path = std::env::var_os("TRUFFLEPIG_BOARD_COPY").expect("path of a board copy");
    let conn =
        Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let compared = assert_windows_equal_scan(&conn);
    assert!(compared > 0);
    println!("compared {compared} commits");
}
