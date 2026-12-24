use super::*;
use crate::local_board::board_queries::board_reads::task_lineage;

fn explain(board: &LocalBoard, sql: &str, parameters: impl Params) -> Vec<String> {
    board
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap()
        .query_map(parameters, |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

struct SeedEntry<'a> {
    plan_id: i64,
    kind: &'a str,
    to_whom: Option<&'a str>,
}

fn seed_analyzed_entries(board: &LocalBoard) {
    for number in 1..=300i64 {
        let entry = match number % 15 {
            0 => SeedEntry {
                plan_id: 1,
                kind: "question",
                to_whom: Some("P1.1"),
            },
            1 => SeedEntry {
                plan_id: 2,
                kind: "question",
                to_whom: None,
            },
            2 => SeedEntry {
                plan_id: 1,
                kind: "answer",
                to_whom: None,
            },
            3 => SeedEntry {
                plan_id: 1,
                kind: "worker_end",
                to_whom: None,
            },
            4 => SeedEntry {
                plan_id: 1,
                kind: "review",
                to_whom: None,
            },
            _ => SeedEntry {
                plan_id: 1,
                kind: "note",
                to_whom: None,
            },
        };
        let supersedes = (number == 100).then_some(15i64);
        board
            .conn
            .execute(
                "INSERT INTO entries(id,plan_id,kind,body,to_whom,supersedes,actor_id,seq,created_at)
                 VALUES(?1,?2,?3,'body',?4,?5,2,?1,?1)",
                params![number, entry.plan_id, entry.kind, entry.to_whom, supersedes],
            )
            .unwrap();
        if number % 5 == 0 {
            board
                .conn
                .execute(
                    "INSERT INTO entry_refs(entry_id,target) VALUES(?1,'P1.1')",
                    [number],
                )
                .unwrap();
        }
        if number % 15 == 2 {
            board
                .conn
                .execute(
                    "INSERT INTO entry_refs(entry_id,target) VALUES(?1,?2)",
                    params![number, format!("E{}", number - 2)],
                )
                .unwrap();
        }
        if number % 15 == 4 {
            board
                .conn
                .execute(
                    "INSERT INTO review_verdicts(entry_id,verdict,count) VALUES(?1,'clean',NULL)",
                    [number],
                )
                .unwrap();
        }
    }
}

fn seed_analyzed_board() -> (tempfile::TempDir, LocalBoard) {
    let (directory, board) = database();
    board
        .conn
        .execute_batch(
            "INSERT INTO actors VALUES(1,'josh','laptop','human','owner'),(2,'josh','laptop','claude','lead');
             INSERT INTO plans(id,title,owner_user,head_revision,created_at)
               VALUES(1,'One','josh',1,1),(2,'Two','josh',1,1);
             INSERT INTO tasks(plan_id,ordinal,title,column_name,seq)
               VALUES(1,1,'Source','doing',1),(2,1,'Dest','doing',2),(1,2,'Other','todo',3);
             INSERT INTO repos(repo_key,origin_label) VALUES('repo-1','origin');",
        )
        .unwrap();
    seed_analyzed_entries(&board);
    board
        .conn
        .execute_batch(
            "INSERT INTO entries(id,plan_id,kind,body,actor_id,seq,created_at,authority_basis)
               VALUES(400,1,'task_transfer','transfer',1,400,400,'owner'),
                     (401,1,'claim','claim 1',2,401,401,'holder'),
                     (402,1,'worker','worker 1',2,402,402,'holder'),
                     (403,1,'progress','p1',2,403,403,'holder'),
                     (404,1,'progress','p2',2,404,404,'holder');
             INSERT INTO task_transfers(source_plan,source_ordinal,destination_plan,destination_ordinal,
               entry_id,source_decide_basis,destination_decide_basis)
               VALUES(1,1,2,1,400,'owner','owner');
             INSERT INTO claims(id,plan_id,task_ordinal,actor_id,entry_id,scope,claimed_at,last_active)
               VALUES(1,1,1,2,401,'scope',401,404);
             INSERT INTO claim_workers(id,claim_id,entry_id,plan_id,task_ordinal,handle,actor_id,model,role,scope,files_json,added_at,last_active)
               VALUES(1,1,402,1,1,'rev',2,'claude-5.5-opus','review','rev','[]',402,404);
             UPDATE entries SET worker_id=1 WHERE id IN (3,4,403,404);
             INSERT INTO progress_facts(entry_id,claim_id,worker_id,head_oid,head_verified,updated_at)
               VALUES(403,1,NULL,'0123456789abcdef0123456789abcdef01234567',1,403),
                     (404,1,1,'abcdef0123456789abcdef0123456789abcdef01',1,404);",
        )
        .unwrap();
    for number in 1..=60i64 {
        let oid = format!("{number:040x}");
        let (plan_id, ordinal) = if number <= 40 { (1, 2) } else { (1, 1) };
        board
            .conn
            .execute(
                "INSERT INTO commits(repo_key,oid,subject,committed_at,author,coauthors,files,insertions,deletions)
                 VALUES('repo-1',?1,'commit',?2,'dev','[]',1,1,0)",
                params![oid, number],
            )
            .unwrap();
        board
            .conn
            .execute(
                "INSERT INTO commit_tasks(repo_key,oid,plan_id,task_ordinal) VALUES('repo-1',?1,?2,?3)",
                params![oid, plan_id, ordinal],
            )
            .unwrap();
    }
    board.conn.execute_batch("ANALYZE;").unwrap();
    (directory, board)
}

fn assert_has_index(plan: &[String], index: &str, forbidden: &[&str]) {
    assert!(
        plan.iter().any(|detail| detail.contains(index)),
        "expected {index} in {plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|detail| forbidden.iter().any(|bad| detail.contains(bad))),
        "unexpected scan in {plan:?}"
    );
}

#[test]
fn task_view_queries_use_v14_indexes_without_table_scans() {
    let (_directory, board) = seed_analyzed_board();

    let entries_plan = explain(
        &board,
        task_lineage::TASK_ENTRIES_QUERY,
        params![1i64, 1i64, 500i64, 50i64],
    );
    assert_has_index(
        &entries_plan,
        "entry_refs_target",
        &[
            "SCAN entries",
            "SCAN addressed",
            "SCAN e",
            "entries_sequence",
        ],
    );
    assert_has_index(&entries_plan, "entries_to_whom", &[]);

    let questions_plan = explain(
        &board,
        task_lineage::TASK_OPEN_QUESTION_QUERY,
        params![1i64, 1i64, 500i64],
    );
    assert_has_index(
        &questions_plan,
        "entry_refs_target",
        &["SCAN entries", "entries_kind_state"],
    );
    assert_has_index(&questions_plan, "entries_to_whom", &[]);
    assert_has_index(&questions_plan, "entries_supersedes", &[]);

    let worker_end_plan = explain(
        &board,
        "SELECT ee.body FROM entries ee WHERE ee.worker_id=?1 AND ee.worker_id IS NOT NULL AND ee.kind='worker_end' ORDER BY ee.seq DESC,ee.id DESC LIMIT 1",
        [1i64],
    );
    assert_has_index(
        &worker_end_plan,
        "entries_worker_kind_seq",
        &["SCAN ", "entries_kind_state"],
    );

    let verdict_plan = explain(
        &board,
        "SELECT v.verdict,v.count FROM entries e CROSS JOIN review_verdicts v ON v.entry_id=e.id WHERE e.worker_id=?1 AND e.worker_id IS NOT NULL AND e.kind='review' ORDER BY e.seq DESC,e.id DESC LIMIT 1",
        [1i64],
    );
    assert_has_index(
        &verdict_plan,
        "entries_worker_kind_seq",
        &["SCAN ", "entries_kind_state"],
    );

    let claims_task_plan = explain(
        &board,
        "SELECT count(*) FROM claims c WHERE c.plan_id=?1 AND c.task_ordinal=?2",
        params![1i64, 1i64],
    );
    assert_has_index(&claims_task_plan, "claims_task", &["SCAN claims"]);

    let claims_entry_plan = explain(&board, "SELECT id FROM claims WHERE entry_id=?1", [401i64]);
    assert_has_index(&claims_entry_plan, "claims_entry", &["SCAN claims"]);

    let commits_plan = explain(
        &board,
        "SELECT COUNT(*),MAX(c.committed_at) FROM commit_tasks t JOIN commits c ON c.repo_key=t.repo_key AND c.oid=t.oid WHERE t.plan_id=?1 AND t.task_ordinal=?2",
        params![1i64, 1i64],
    );
    assert_has_index(&commits_plan, "commit_tasks_task", &["SCAN t"]);

    for worker_id in [None, Some(1i64)] {
        let progress_plan = explain(
            &board,
            "SELECT head_oid,head_verified,entry_id,updated_at FROM progress_facts WHERE claim_id=?1 AND worker_id IS ?2 AND head_oid IS NOT NULL ORDER BY entry_id DESC LIMIT 1",
            params![1i64, worker_id],
        );
        assert_has_index(
            &progress_plan,
            "progress_facts_claim_worker_entry",
            &["USE TEMP B-TREE FOR ORDER BY"],
        );
    }
}
