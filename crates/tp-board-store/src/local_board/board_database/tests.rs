mod database_opening_tests;
mod manual_link_migration_tests;
mod migration_pins;
mod repository_migration_tests;
mod schema_eleven_tests;
mod schema_fourteen_tests;
mod schema_nine_tests;
mod schema_refusal_tests;
mod schema_repair_tests;
mod schema_ten_tests;
mod schema_thirteen_tests;
mod schema_twelve_tests;

pub(super) use schema_refusal_tests::upgrade_schema_before_lock;

use super::*;

fn directory() -> tempfile::TempDir {
    tp_test_support::scratch("board-test-")
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "debt: P98.7 split populated v1 schema migration scenario test"
)]
fn populated_v1_migration_preserves_durable_evidence() {
    let directory = directory();
    let path = directory.path().join("board.sqlite3");
    let legacy = Connection::open(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    legacy.execute_batch(SCHEMA_V1).unwrap();
    legacy.execute_batch(r#"
    INSERT INTO actors VALUES(1,'josh','host','codex','session');
    INSERT INTO agent_sessions VALUES(1,'model','xhigh',7,1,10,20);
    INSERT INTO repos VALUES('repo','origin');
    INSERT INTO repo_paths VALUES('repo','host','/repo',NULL,'old-digest');
    INSERT INTO texts VALUES('body','original SSOT');
    INSERT INTO plans VALUES(1,'Plan','josh','codex',1,1,10);
    INSERT INTO plan_repos VALUES(1,'repo');
    INSERT INTO entries VALUES(1,1,'decision','created',NULL,NULL,1,'model','xhigh','repo',NULL,'old',1,10);
    INSERT INTO entries VALUES(2,1,'proposal','proposed',NULL,NULL,1,'model','xhigh','repo','open','old',2,11);
    INSERT INTO entries VALUES(3,1,'feedback','report',NULL,NULL,1,'model','xhigh','repo','open','old',3,12);
    INSERT INTO entry_refs VALUES(2,'P1@1');
    INSERT INTO revisions VALUES(1,1,'body','create',1,1,1);
    INSERT INTO proposals VALUES(2,1,1,'body','open',NULL,NULL);
    INSERT INTO tasks VALUES(1,1,'Task','doing','codex','Scope',1);
    INSERT INTO claims VALUES(1,1,1,1,1,'scope',10,20,NULL,NULL);
    INSERT INTO commits VALUES('repo','0123456789012345678901234567890123456789','commit',12,'author','[]',0,'[]',0,0);
    INSERT INTO commit_plans VALUES('repo','0123456789012345678901234567890123456789',1,1,1);
    INSERT INTO board_feedback VALUES(3,'wrong','1','build','cwd',NULL,'[]','import');
    INSERT INTO feedback_imports VALUES('import',3);
    INSERT INTO events VALUES(1,1,'decision','P1',NULL,1,'created',10);
    INSERT INTO events VALUES(2,1,'proposal','E2',NULL,1,'proposed',11);
    INSERT INTO operation_dedupes VALUES('operation','{"api":1,"backend":"legacy","result":{"result":"change",
 "data":{"entry":"E1","seq":1,"plan":"P1","revision":"P1@1","task":null,"deduplicated":false}},"warnings":[]}',20);
    PRAGMA user_version=1;
    "#).unwrap();
    drop(legacy);
    let (conn, _) = open(&path).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    for (table, count) in [
        ("actors", 2),
        ("agent_sessions", 1),
        ("entries", 4),
        ("entry_refs", 1),
        ("revisions", 1),
        ("proposals", 1),
        ("tasks", 1),
        ("claims", 1),
        ("commits", 1),
        ("commit_plans", 1),
        ("commit_tasks", 1),
        ("board_feedback", 1),
        ("feedback_imports", 1),
        ("events", 3),
    ] {
        assert_eq!(
            conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            count,
            "{table}"
        );
    }
    assert_eq!(
        conn.query_row("SELECT body FROM texts", [], |row| row.get::<_, String>(0))
            .unwrap(),
        "original SSOT"
    );
    assert_eq!(
        conn.query_row(
            "SELECT user,host,harness,session FROM actors WHERE id=1",
            [],
            |row| Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        )
        .unwrap(),
        (
            "josh".into(),
            "host".into(),
            "codex".into(),
            "session".into()
        )
    );
    assert_eq!(
        conn.query_row(
            "SELECT id,plan_id,kind,body,actor_id,seq,created_at FROM entries WHERE id=1",
            [],
            |row| Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
            ))
        )
        .unwrap(),
        (1, 1, "decision".to_owned(), "created".to_owned(), 1, 1, 10)
    );
    assert_eq!(
        conn.query_row("SELECT task_ordinal FROM commit_tasks", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    for table in ["commit_plans", "commit_tasks"] {
        assert_eq!(
            conn.query_row(&format!("SELECT source FROM {table}"), [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "scan",
            "{table} provenance backfills to scan"
        );
    }
    assert_eq!(
        conn.query_row("SELECT via FROM entries WHERE id=3", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "outbox"
    );
    assert_eq!(
        conn.query_row("SELECT model,effort FROM events WHERE seq=1", [], |row| Ok(
            (row.get::<_, String>(0)?, row.get::<_, String>(1)?)
        ))
        .unwrap(),
        ("model".into(), "xhigh".into())
    );
    assert_eq!(
        conn.query_row("SELECT delegated_by FROM claims WHERE id=1", [], |row| {
            row.get::<_, Option<i64>>(0)
        })
        .unwrap(),
        None
    );
    assert_eq!(
        conn.query_row(
            "SELECT cursor_seq,first_seen,last_seen FROM agent_sessions",
            [],
            |row| Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?
            ))
        )
        .unwrap(),
        (7, 10, 20)
    );
    assert_eq!(
        conn.query_row("SELECT count(*) FROM operation_dedupes", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        0,
        "API 11 discards operation receipts with the older wire shape"
    );
    assert_eq!(
        conn.query_row(
            "SELECT import_key,entry_id FROM feedback_imports",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        )
        .unwrap(),
        ("import".to_owned(), 3),
        "permanent feedback identity survives operation receipt invalidation"
    );
    assert!(
        conn.prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query([])
            .unwrap()
            .next()
            .unwrap()
            .is_none()
    );
    conn.execute(
        "UPDATE proposals SET state='superseded' WHERE entry_id=2",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE claims SET ended_at=30,end_reason='resumed' WHERE id=1",
        [],
    )
    .unwrap();
    drop(conn);
    let (conn, _) = open(&path).unwrap();
    assert_eq!(
        conn.query_row("SELECT state FROM proposals", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "superseded"
    );
    assert!(
        conn.prepare("SELECT bound_plan FROM agent_sessions")
            .is_err()
    );
    assert!(conn.prepare("SELECT dedupe_key FROM entries").is_err());
    assert!(conn.prepare("SELECT tips_digest FROM repo_paths").is_err());
}
