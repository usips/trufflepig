//! Which links of listed commits a scan still has to write. Reads one repository's
//! stored links once, so commits that are already linked cost no transaction.
//! Mirrors `commit_link_writes::link_one_commit`, which decides under the write lock.
use super::worker_reads::worker_for_address;
use crate::local_board::board_writes::entry_writes::task_link_suppressed;
use crate::local_board::{BoardError, row_number, sql_error, sql_number};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tp_board_domain::board_ids::{PlanId, RepoKey, TaskId};
use tp_board_domain::board_protocol::{CommitLinkGaps, LinkedCommit, WorkerAddress};

/// One commit's stored plan and task links.
#[derive(Default)]
struct StoredLinks {
    plans: Vec<PlanId>,
    tasks: Vec<TaskId>,
    has_workers: bool,
}

pub(in crate::local_board) fn commit_link_gaps(
    conn: &Connection,
    repo_key: &RepoKey,
    commits: &[LinkedCommit],
) -> Result<CommitLinkGaps, BoardError> {
    let mut gaps = CommitLinkGaps::default();
    if commits.is_empty() {
        return Ok(gaps);
    }
    let snapshot = conn.unchecked_transaction().map_err(sql_error)?;
    let stored = stored_links(conn, repo_key)?;
    let mut known = KnownReferences::default();
    let mut unknown_workers = HashSet::new();
    for commit in commits {
        let links = stored.get(commit.oid.to_hex().as_str());
        let requested = known.valid_links(conn, commit, &mut gaps)?;
        if requested.is_empty() {
            continue;
        }
        for worker in &commit.worker_refs {
            if !known.worker(conn, worker)? && unknown_workers.insert(worker.clone()) {
                gaps.unknown.unknown_workers.push(worker.clone());
            }
        }
        let mut linkable =
            links.is_some_and(|links| !links.has_workers && !commit.worker_refs.is_empty());
        for (plan, tasks) in requested {
            linkable = linkable || needs_link(conn, commit, links, plan, &tasks)?;
        }
        if linkable {
            gaps.linkable.insert(commit.oid.clone());
        }
    }
    gaps.unknown.unknown_plans.sort_unstable();
    gaps.unknown.unknown_plans.dedup();
    gaps.unknown.unknown_tasks.sort_unstable();
    gaps.unknown.unknown_tasks.dedup();
    snapshot.commit().map_err(sql_error)?;
    Ok(gaps)
}

/// Whether the plan association or one of its tasks is missing and not suppressed.
fn needs_link(
    conn: &Connection,
    commit: &LinkedCommit,
    links: Option<&StoredLinks>,
    plan: PlanId,
    tasks: &BTreeSet<TaskId>,
) -> Result<bool, BoardError> {
    let plan_stored = links.is_some_and(|links| links.plans.contains(&plan));
    if tasks.is_empty() {
        return Ok(!plan_stored);
    }
    for task in tasks {
        let stored = links.is_some_and(|links| links.tasks.contains(task));
        // A stored task link also proves that its plan may be linked.
        if (!stored || !plan_stored)
            && !task_link_suppressed(conn, &commit.repo_key, &commit.oid, *task)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn stored_links(
    conn: &Connection,
    repo_key: &RepoKey,
) -> Result<HashMap<Box<str>, StoredLinks>, BoardError> {
    let mut stored: HashMap<Box<str>, StoredLinks> = HashMap::new();
    let mut commits = conn
        .prepare("SELECT oid,worker_refs_json<>'[]' FROM commits WHERE repo_key=?1")
        .map_err(sql_error)?;
    let mut rows = commits.query([repo_key.as_str()]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let links = stored.entry(row.get(0).map_err(sql_error)?).or_default();
        links.has_workers = row.get(1).map_err(sql_error)?;
    }
    let mut plans = conn
        .prepare("SELECT oid,plan_id FROM commit_plans WHERE repo_key=?1")
        .map_err(sql_error)?;
    let mut rows = plans.query([repo_key.as_str()]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let links = stored.entry(row.get(0).map_err(sql_error)?).or_default();
        links
            .plans
            .push(PlanId::new(row_number(row, 1).map_err(sql_error)?).map_err(BoardError::from)?);
    }
    let mut tasks = conn
        .prepare("SELECT oid,plan_id,task_ordinal FROM commit_tasks WHERE repo_key=?1")
        .map_err(sql_error)?;
    let mut rows = tasks.query([repo_key.as_str()]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let links = stored.entry(row.get(0).map_err(sql_error)?).or_default();
        let plan = PlanId::new(row_number(row, 1).map_err(sql_error)?).map_err(BoardError::from)?;
        let ordinal = row_number(row, 2).map_err(sql_error)?;
        links
            .tasks
            .push(TaskId::new(plan, ordinal).map_err(BoardError::from)?);
    }
    Ok(stored)
}

/// Existence of the plans, tasks, and workers one listing names, each read once.
#[derive(Default)]
struct KnownReferences {
    plans: HashMap<PlanId, bool>,
    tasks: HashMap<TaskId, bool>,
    workers: HashMap<WorkerAddress, bool>,
}

impl KnownReferences {
    /// The commit's requested links whose plan and task exist; the rest are recorded.
    fn valid_links(
        &mut self,
        conn: &Connection,
        commit: &LinkedCommit,
        gaps: &mut CommitLinkGaps,
    ) -> Result<BTreeMap<PlanId, BTreeSet<TaskId>>, BoardError> {
        let mut valid = BTreeMap::<PlanId, BTreeSet<TaskId>>::new();
        let mut requested = Vec::with_capacity(commit.plans.len() + commit.worker_refs.len());
        for link in &commit.plans {
            let task = link
                .task_ordinal
                .map(|ordinal| TaskId::new(link.plan_id, ordinal))
                .transpose()
                .map_err(BoardError::from)?;
            requested.push((link.plan_id, task));
        }
        requested.extend(
            commit
                .worker_refs
                .iter()
                .map(|worker| (worker.task.plan, Some(worker.task))),
        );
        for (plan, task) in requested {
            if !self.plan(conn, plan)? {
                gaps.unknown.unknown_plans.push(plan);
                continue;
            }
            let tasks = valid.entry(plan).or_default();
            if let Some(task) = task {
                if self.task(conn, task)? {
                    tasks.insert(task);
                } else {
                    gaps.unknown.unknown_tasks.push(task);
                }
            }
        }
        Ok(valid)
    }

    fn plan(&mut self, conn: &Connection, plan: PlanId) -> Result<bool, BoardError> {
        if let Some(known) = self.plans.get(&plan) {
            return Ok(*known);
        }
        let exists = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM plans WHERE id=?1)",
                [sql_number(plan.get())],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        self.plans.insert(plan, exists);
        Ok(exists)
    }

    fn task(&mut self, conn: &Connection, task: TaskId) -> Result<bool, BoardError> {
        if let Some(known) = self.tasks.get(&task) {
            return Ok(*known);
        }
        let exists = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE plan_id=?1 AND ordinal=?2)",
                params![sql_number(task.plan.get()), sql_number(task.ordinal.get())],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        self.tasks.insert(task, exists);
        Ok(exists)
    }

    fn worker(&mut self, conn: &Connection, worker: &WorkerAddress) -> Result<bool, BoardError> {
        if let Some(known) = self.workers.get(worker) {
            return Ok(*known);
        }
        let exists = worker_for_address(conn, worker)?.is_some();
        self.workers.insert(worker.clone(), exists);
        Ok(exists)
    }
}
