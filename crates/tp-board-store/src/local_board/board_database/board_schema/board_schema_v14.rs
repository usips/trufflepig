//! Read-path indexes for task detail, worker evidence, claims, commits, and progress.

pub(in crate::local_board::board_database) const SCHEMA_V14: &str = r#"
CREATE INDEX IF NOT EXISTS entries_to_whom ON entries(to_whom,id) WHERE to_whom IS NOT NULL;
CREATE INDEX IF NOT EXISTS entries_worker_kind_seq ON entries(worker_id,kind,seq DESC,id DESC) WHERE worker_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS claims_task ON claims(plan_id,task_ordinal,id);
CREATE INDEX IF NOT EXISTS claims_entry ON claims(entry_id);
CREATE INDEX IF NOT EXISTS commit_tasks_task ON commit_tasks(plan_id,task_ordinal,repo_key,oid);
CREATE INDEX IF NOT EXISTS progress_facts_claim_worker_entry ON progress_facts(claim_id,worker_id,entry_id DESC);
"#;
