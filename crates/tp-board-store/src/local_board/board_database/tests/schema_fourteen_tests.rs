use super::*;
use std::path::Path;

fn seed_v13_fixture(path: &Path) {
    seed_storage_schema(path, 13).unwrap();
    let legacy = Connection::open(path).unwrap();
    legacy
        .execute_batch(
            "PRAGMA foreign_keys=ON;
             INSERT INTO actors(id,user,host,harness,session)
               VALUES(1,'owner','host','human','owner'),(2,'owner','host','claude','lead');
             INSERT INTO plans(id,title,owner_user,head_revision,created_at)
               VALUES(1,'Indexed plan','owner',1,100);
             INSERT INTO tasks(plan_id,ordinal,title,column_name,seq)
               VALUES(1,1,'Task one','doing',10);
             INSERT INTO entries(id,plan_id,kind,body,to_whom,actor_id,seq,created_at,authority_basis)
               VALUES(1,1,'claim','claimed P1.1',NULL,2,10,100,'holder'),
                     (2,1,'worker','added P1.1/rev',NULL,2,11,101,'holder'),
                     (3,1,'question','need check','P1.1',2,12,102,'holder'),
                     (4,1,'progress','step 1/2',NULL,2,13,103,'holder');
             INSERT INTO claims(id,plan_id,task_ordinal,actor_id,entry_id,scope,claimed_at,last_active)
               VALUES(1,1,1,2,1,'scope',100,103);
             INSERT INTO claim_workers(id,claim_id,entry_id,plan_id,task_ordinal,handle,actor_id,model,role,scope,files_json,added_at,last_active)
               VALUES(1,1,2,1,1,'rev',2,'claude-5.5-opus','review','rev','[\"src/lib.rs\"]',101,103);
             UPDATE entries SET worker_id=1 WHERE id=4;
             INSERT INTO progress_facts(entry_id,claim_id,worker_id,step_done,step_total,updated_at)
               VALUES(4,1,1,1,2,103);
             INSERT INTO repos(repo_key,origin_label) VALUES('repo-a','origin');
             INSERT INTO commits(repo_key,oid,subject,committed_at,author,coauthors,files,insertions,deletions)
               VALUES('repo-a','0123456789abcdef0123456789abcdef01234567','fix',104,'dev','[]',1,2,1);
             INSERT INTO commit_tasks(repo_key,oid,plan_id,task_ordinal)
               VALUES('repo-a','0123456789abcdef0123456789abcdef01234567',1,1);
             INSERT INTO operation_dedupes(dedupe_key,reply_json,created_at,actor_id)
               VALUES('retained-v13','{\"ok\":true}',103,2);",
        )
        .unwrap();
}

#[test]
fn v14_adds_task_read_indexes_and_preserves_existing_data() {
    let directory = directory();
    let path = directory.path().join("board.sqlite3");
    seed_v13_fixture(&path);

    let (migrated, _) = open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 14);
    for index in [
        "entries_to_whom",
        "entries_worker_kind_seq",
        "claims_task",
        "claims_entry",
        "commit_tasks_task",
        "progress_facts_claim_worker_entry",
    ] {
        let exists: bool = migrated
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name=?1)",
                [index],
                |row| row.get(0),
            )
            .unwrap();
        assert!(exists, "missing v14 index {index}");
    }
    let to_whom: String = migrated
        .query_row("SELECT to_whom FROM entries WHERE id=3", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(to_whom, "P1.1");
    let worker_id: i64 = migrated
        .query_row("SELECT worker_id FROM entries WHERE id=4", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(worker_id, 1);
    let commit_count: i64 = migrated
        .query_row(
            "SELECT count(*) FROM commit_tasks WHERE plan_id=1 AND task_ordinal=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(commit_count, 1);
    let progress_count: i64 = migrated
        .query_row(
            "SELECT count(*) FROM progress_facts WHERE claim_id=1 AND worker_id=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(progress_count, 1);
    let receipt: String = migrated
        .query_row(
            "SELECT reply_json FROM operation_dedupes WHERE dedupe_key='retained-v13'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(receipt, "{\"ok\":true}");
    let integrity: String = migrated
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    assert!(
        migrated
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query([])
            .unwrap()
            .next()
            .unwrap()
            .is_none()
    );
}
