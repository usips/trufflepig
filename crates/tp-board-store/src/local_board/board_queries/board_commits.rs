//! Commit metadata reads preserve every plan/task link and bound plan projections.
use super::super::{
    BoardError, actor_from_row, delegated_actor_from_row, invalid, row_number, sql_error,
    sql_number, sqlite_u64,
};
use rusqlite::{Connection, params};
use tp_board_domain::board_protocol::BoardErrorCode;
use tp_board_domain::{
    board_ids::{EntryId, EventSeq, PlanId, RepoKey, TaskId},
    board_protocol::{
        CommitClaimBasis, CommitClaimLink, CommitPlanLink, LinkedCommit, ManualCommitLink,
        WorkerAddress,
    },
};

const COMMIT_COLUMNS: &str = "c.repo_key,c.oid,c.subject,c.committed_at,c.author,c.coauthors,c.files,c.insertions,c.deletions,c.worker_refs_json";
const PLAN_WINDOW: &str = concat!(
    "EXISTS(SELECT 1 FROM commit_plans p WHERE p.repo_key=c.repo_key AND p.oid=c.oid AND p.plan_id=?1) ",
    "AND c.committed_at>=?2 AND c.committed_at<=?3"
);

/// A plan's commits in a time window. `CROSS JOIN` starts from the plan's links,
/// which are unique per commit, instead of scanning every commit.
const PLAN_COMMITS: &str = concat!(
    "commit_plans link CROSS JOIN commits c ON c.repo_key=link.repo_key AND c.oid=link.oid ",
    "WHERE link.plan_id=?1 AND c.committed_at>=?2 AND c.committed_at<=?3"
);

pub(in crate::local_board) fn linked_commits_bounded(
    conn: &Connection,
    plan: PlanId,
    start: i64,
    end: i64,
    limit: usize,
) -> Result<(Vec<LinkedCommit>, usize), BoardError> {
    let bound = i64::try_from(
        limit
            .checked_add(1)
            .ok_or_else(|| invalid(BoardErrorCode::InvalidOptions, "commit limit overflow"))?,
    )
    .map_err(|_| {
        invalid(
            BoardErrorCode::InvalidOptions,
            "commit limit exceeds SQLite range",
        )
    })?;
    let total: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {PLAN_COMMITS}"),
            params![sql_number(plan.get()), start, end],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let total = usize::try_from(total).map_err(|_| {
        invalid(
            BoardErrorCode::BoardUnavailable,
            "commit count exceeds platform range",
        )
    })?;
    let commits = read_plan_window(conn, plan, start, end, bound, limit)?;
    let omitted = total.saturating_sub(commits.len());
    Ok((commits, omitted))
}

pub(in crate::local_board) fn linked_commits_all(
    conn: &Connection,
    plan: PlanId,
    start: i64,
    end: i64,
) -> Result<Vec<LinkedCommit>, BoardError> {
    read_plan_window(conn, plan, start, end, -1, usize::MAX)
}

struct TaskCommitStats {
    total: i64,
    latest_at: Option<i64>,
}

/// Reads only task-level links, newest first internally and chronological in the reply.
pub(in crate::local_board) fn linked_commits_for_task(
    conn: &Connection,
    task: TaskId,
    limit: usize,
) -> Result<(Vec<LinkedCommit>, usize, Option<i64>), BoardError> {
    let stats = conn
        .query_row(
            concat!(
                "SELECT COUNT(*),MAX(c.committed_at) FROM commit_tasks t JOIN commits c ",
                "ON c.repo_key=t.repo_key AND c.oid=t.oid ",
                "WHERE t.plan_id=?1 AND t.task_ordinal=?2"
            ),
            params![sql_number(task.plan.get()), sql_number(task.ordinal.get())],
            |row| {
                Ok(TaskCommitStats {
                    total: row.get(0)?,
                    latest_at: row.get(1)?,
                })
            },
        )
        .map_err(sql_error)?;
    let total = usize::try_from(stats.total).map_err(|_| {
        invalid(
            BoardErrorCode::BoardUnavailable,
            "commit count exceeds platform range",
        )
    })?;
    let latest_at = stats.latest_at;
    let bound = i64::try_from(
        limit
            .checked_add(1)
            .ok_or_else(|| invalid(BoardErrorCode::InvalidOptions, "commit limit overflow"))?,
    )
    .map_err(|_| {
        invalid(
            BoardErrorCode::InvalidOptions,
            "commit limit exceeds SQLite range",
        )
    })?;
    let sql = format!(
        "SELECT {COMMIT_COLUMNS} FROM commits c JOIN commit_tasks t ON t.repo_key=c.repo_key AND t.oid=c.oid WHERE t.plan_id=?1 AND t.task_ordinal=?2 ORDER BY c.committed_at DESC,c.repo_key DESC,c.oid DESC LIMIT ?3"
    );
    let mut statement = conn.prepare(&sql).map_err(sql_error)?;
    let mut rows = statement
        .query(params![
            sql_number(task.plan.get()),
            sql_number(task.ordinal.get()),
            bound
        ])
        .map_err(sql_error)?;
    let mut commits = Vec::with_capacity(limit.min(200));
    while let Some(row) = rows.next().map_err(sql_error)? {
        if commits.len() == limit {
            break;
        }
        commits.push(decode_commit(conn, row)?);
    }
    commits.reverse();
    let omitted = total.saturating_sub(commits.len());
    Ok((commits, omitted, latest_at))
}

pub(in crate::local_board) fn manual_commit_links_window(
    conn: &Connection,
    plan: PlanId,
    start: i64,
    end: i64,
) -> Result<Vec<ManualCommitLink>, BoardError> {
    let mut statement = conn
        .prepare(&format!(
            concat!(
                "SELECT c.repo_key,c.oid,t.task_ordinal,p.entry_id,t.link_seq,",
                "a.user,a.host,a.harness,a.session FROM commits c ",
                "JOIN commit_plans p ON p.repo_key=c.repo_key AND p.oid=c.oid ",
                "JOIN commit_tasks t ON t.repo_key=p.repo_key AND t.oid=p.oid AND t.plan_id=p.plan_id ",
                "LEFT JOIN events e ON e.seq=t.link_seq ",
                "LEFT JOIN actors a ON a.id=e.actor_id ",
                "WHERE {PLAN_WINDOW} AND p.plan_id=?1 AND t.source='manual' ",
                "ORDER BY c.committed_at,c.repo_key,c.oid,t.task_ordinal"
            ),
            PLAN_WINDOW = PLAN_WINDOW
        ))
        .map_err(sql_error)?;
    let mut rows = statement
        .query(params![sql_number(plan.get()), start, end])
        .map_err(sql_error)?;
    let mut links = Vec::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        let repo_key = row
            .get::<_, String>(0)
            .map_err(sql_error)?
            .parse()
            .map_err(BoardError::from)?;
        let oid = row
            .get::<_, String>(1)
            .map_err(sql_error)?
            .parse::<tp_kernel::identity::GitOid>()
            .map_err(BoardError::from)?;
        let task_ordinal = row_number(row, 2).map_err(sql_error)?;
        let entry =
            EntryId::new(row_number(row, 3).map_err(sql_error)?).map_err(BoardError::from)?;
        let link_seq = row
            .get::<_, Option<i64>>(4)
            .map_err(sql_error)?
            .map(sqlite_u64)
            .transpose()?
            .map(EventSeq::new);
        let actor = if link_seq.is_some()
            && row
                .get::<_, Option<String>>(5)
                .map_err(sql_error)?
                .is_some()
        {
            Some(actor_from_row(row, 5).map_err(sql_error)?)
        } else {
            None
        };
        links.push(ManualCommitLink {
            repo_key,
            oid,
            task: TaskId::new(plan, task_ordinal).map_err(BoardError::from)?,
            entry,
            seq: link_seq,
            actor,
        });
    }
    Ok(links)
}

fn read_plan_window(
    conn: &Connection,
    plan: PlanId,
    start: i64,
    end: i64,
    bound: i64,
    limit: usize,
) -> Result<Vec<LinkedCommit>, BoardError> {
    let mut statement = conn
        .prepare(&format!(
            concat!(
                "SELECT {COMMIT_COLUMNS} FROM {PLAN_COMMITS} ",
                "ORDER BY c.committed_at,c.repo_key,c.oid LIMIT ?4"
            ),
            COMMIT_COLUMNS = COMMIT_COLUMNS,
            PLAN_COMMITS = PLAN_COMMITS
        ))
        .map_err(sql_error)?;
    let mut rows = statement
        .query(params![sql_number(plan.get()), start, end, bound])
        .map_err(sql_error)?;
    let mut result = Vec::with_capacity(limit.min(200));
    while let Some(row) = rows.next().map_err(sql_error)? {
        if result.len() == limit {
            break;
        }
        result.push(decode_commit(conn, row)?);
    }
    Ok(result)
}

pub(in crate::local_board) fn linked_commit_for_entry(
    conn: &Connection,
    entry: EntryId,
) -> Result<Option<LinkedCommit>, BoardError> {
    let mut statement = conn
        .prepare(&format!(
            concat!(
                "SELECT {COMMIT_COLUMNS} FROM commits c JOIN commit_plans p ",
                "ON p.repo_key=c.repo_key AND p.oid=c.oid WHERE p.entry_id=?1 LIMIT 1"
            ),
            COMMIT_COLUMNS = COMMIT_COLUMNS
        ))
        .map_err(sql_error)?;
    let mut rows = statement
        .query([sql_number(entry.get())])
        .map_err(sql_error)?;
    rows.next()
        .map_err(sql_error)?
        .map(|row| decode_commit(conn, row))
        .transpose()
}

fn decode_commit(conn: &Connection, row: &rusqlite::Row<'_>) -> Result<LinkedCommit, BoardError> {
    let repo_key: RepoKey = row
        .get::<_, String>(0)
        .map_err(sql_error)?
        .parse()
        .map_err(BoardError::from)?;
    let oid: tp_kernel::identity::GitOid = row
        .get::<_, String>(1)
        .map_err(sql_error)?
        .parse()
        .map_err(BoardError::from)?;
    let oid_hex = oid.to_hex();
    let mut links = conn
        .prepare(concat!(
            "SELECT p.plan_id,t.task_ordinal FROM commit_plans p ",
            "LEFT JOIN commit_tasks t ON t.repo_key=p.repo_key AND t.oid=p.oid AND t.plan_id=p.plan_id ",
            "WHERE p.repo_key=?1 AND p.oid=?2 ORDER BY p.plan_id,t.task_ordinal"
        ))
        .map_err(sql_error)?;
    let plans = links
        .query_map(params![repo_key.as_str(), oid_hex.as_str()], |row| {
            Ok((row_number(row, 0)?, row.get::<_, Option<i64>>(1)?))
        })
        .map_err(sql_error)?
        .map(|link| {
            let (id, ordinal) = link.map_err(sql_error)?;
            Ok(CommitPlanLink {
                plan_id: PlanId::new(id).map_err(BoardError::from)?,
                task_ordinal: ordinal.map(sqlite_u64).transpose()?,
            })
        })
        .collect::<Result<Vec<_>, BoardError>>()?;
    let coauthors: String = row.get(5).map_err(sql_error)?;
    let worker_refs: String = row.get(9).map_err(sql_error)?;
    let mut claim_statement = conn
        .prepare(concat!(
            "SELECT t.plan_id,t.task_ordinal,t.claim_entry,t.attribution_basis,",
            "a.user,a.host,a.harness,a.session FROM commit_tasks t ",
            "LEFT JOIN actors a ON a.id=t.claim_actor_id ",
            "WHERE t.repo_key=?1 AND t.oid=?2 AND t.claim_entry IS NOT NULL ",
            "ORDER BY t.plan_id,t.task_ordinal"
        ))
        .map_err(sql_error)?;
    let claim_rows = claim_statement
        .query_map(params![repo_key.as_str(), oid_hex.as_str()], |row| {
            Ok((
                row_number(row, 0)?,
                row_number(row, 1)?,
                row_number(row, 2)?,
                row.get::<_, Option<String>>(3)?,
                delegated_actor_from_row(row, 4)?,
            ))
        })
        .map_err(sql_error)?;
    let mut claim_links = Vec::new();
    for claim_row in claim_rows {
        let (plan, ordinal, entry, basis, actor) = claim_row.map_err(sql_error)?;
        let basis = match basis.as_deref() {
            Some("claim_window") => CommitClaimBasis::ClaimWindow,
            other => {
                return Err(invalid(
                    BoardErrorCode::BoardUnavailable,
                    format!("unknown commit attribution basis {other:?}"),
                ));
            }
        };
        claim_links.push(CommitClaimLink {
            task: TaskId::new(PlanId::new(plan).map_err(BoardError::from)?, ordinal)
                .map_err(BoardError::from)?,
            claim: EntryId::new(entry).map_err(BoardError::from)?,
            basis,
            actor,
        });
    }
    Ok(LinkedCommit {
        repo_key,
        oid,
        subject: row.get(2).map_err(sql_error)?,
        committed_at: row.get(3).map_err(sql_error)?,
        author: row.get(4).map_err(sql_error)?,
        coauthors: serde_json::from_str(&coauthors)
            .map_err(|error| invalid(BoardErrorCode::BoardUnavailable, error.to_string()))?,
        files: row_number(row, 6).map_err(sql_error)?,
        insertions: row_number(row, 7).map_err(sql_error)?,
        deletions: row_number(row, 8).map_err(sql_error)?,
        plans,
        worker_refs: serde_json::from_str::<Vec<WorkerAddress>>(&worker_refs)
            .map_err(|error| invalid(BoardErrorCode::BoardUnavailable, error.to_string()))?,
        claim_links,
    })
}

#[cfg(test)]
mod tests {
    mod plan_commits_tests;

    use super::*;

    #[test]
    fn bounded_commits_count_omissions_and_entry_lookup_retains_every_link() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(concat!(
            "CREATE TABLE commits(repo_key TEXT,oid TEXT,subject TEXT,committed_at INTEGER,author TEXT,",
            "coauthors TEXT,files INTEGER,insertions INTEGER,deletions INTEGER,worker_refs_json TEXT NOT NULL DEFAULT '[]'); ",
            "CREATE TABLE commit_plans(repo_key TEXT,oid TEXT,plan_id INTEGER,entry_id INTEGER); ",
            "CREATE TABLE commit_tasks(repo_key TEXT,oid TEXT,plan_id INTEGER,task_ordinal INTEGER,claim_entry INTEGER,attribution_basis TEXT,claim_actor_id INTEGER); ",
            "CREATE TABLE actors(id INTEGER PRIMARY KEY,user TEXT,host TEXT,harness TEXT,session TEXT);"
        ))
        .unwrap();
        let key = "a".repeat(40);
        for number in 1..=3 {
            let oid = format!("{number:040x}");
            conn.execute(
                "INSERT INTO commits VALUES(?1,?2,?3,?4,'Fixture','[]',1,2,3,'[]')",
                params![key, oid, format!("commit{number}"), number],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO commit_plans VALUES(?1,?2,1,?3)",
                params![key, oid, number],
            )
            .unwrap();
        }
        let first = format!("{:040x}", 1);
        conn.execute(
            "INSERT INTO commit_plans VALUES(?1,?2,2,99)",
            params![key, first],
        )
        .unwrap();
        for task in [1, 2] {
            conn.execute(
                "INSERT INTO commit_tasks VALUES(?1,?2,1,?3,NULL,NULL,NULL)",
                params![key, first, task],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO actors VALUES(1,'fixture','host','codex','claim-session')",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE commits SET worker_refs_json='[{\"task\":\"P1.1\",\"handle\":\"agent-1\"}]' WHERE oid=?1",
            [&first],
        )
        .unwrap();
        conn.execute(
            "UPDATE commit_tasks SET claim_entry=77,attribution_basis='claim_window',claim_actor_id=1 WHERE oid=?1 AND task_ordinal=1",
            [&first],
        )
        .unwrap();
        let (commits, omitted) =
            linked_commits_bounded(&conn, PlanId::new(1).unwrap(), 0, 10, 2).unwrap();
        assert_eq!(
            commits
                .iter()
                .map(|commit| commit.subject.as_str())
                .collect::<Vec<_>>(),
            ["commit1", "commit2"]
        );
        assert_eq!(omitted, 1);
        let full = linked_commit_for_entry(&conn, EntryId::new(1).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(full.plans.len(), 3);
        assert_eq!(full.plans[0].task_ordinal, Some(1));
        assert_eq!(full.plans[1].task_ordinal, Some(2));
        assert_eq!(full.plans[2].plan_id, PlanId::new(2).unwrap());
        assert_eq!(full.insertions, 2);
        assert_eq!(
            full.worker_refs,
            [WorkerAddress::parse("P1.1/agent-1").unwrap()]
        );
        assert_eq!(full.claim_links.len(), 1);
        assert_eq!(
            full.claim_links[0].task,
            TaskId::new(PlanId::new(1).unwrap(), 1).unwrap()
        );
        assert_eq!(full.claim_links[0].claim, EntryId::new(77).unwrap());
        assert_eq!(
            full.claim_links[0].actor.as_ref().unwrap().session,
            "claim-session"
        );
        let (task_commits, omitted, latest) =
            linked_commits_for_task(&conn, TaskId::new(PlanId::new(1).unwrap(), 1).unwrap(), 1)
                .unwrap();
        assert_eq!(task_commits.len(), 1);
        assert_eq!(task_commits[0].oid, first.parse().unwrap());
        assert_eq!(omitted, 0);
        assert_eq!(latest, Some(1));
        assert!(
            linked_commit_for_entry(&conn, EntryId::new(42).unwrap())
                .unwrap()
                .is_none()
        );
    }
}
