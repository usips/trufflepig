mod commit_chain;
mod legacy_database;
mod storage_bounds;
pub(super) use commit_chain::view_commits;
pub(super) use legacy_database::LEGACY_DATABASE;
pub(super) use storage_bounds::{capacity, try_write_lease, write_lease};

use super::{
    Connection, GitOid, GitRepository, History, MAX_COMMITS, Result, Value, commands,
    history_worker,
};
use rusqlite::{OptionalExtension, params};
use serde_json::json;

/// Views no request renewed for this long are dropped.
const VIEW_RETENTION_SECONDS: i64 = 30 * 86400;

/// Runs before every capacity check: a database filled by expired views must be
/// able to accept the next one.
fn prune_expired_views(conn: &Connection, now: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM views WHERE updated<?1",
        [now - VIEW_RETENTION_SECONDS],
    )?;
    Ok(())
}

pub(super) fn schedule(history: &History) -> Result<()> {
    let time = tp_index::results::now();
    prune_expired_views(&history.conn, time)?;
    capacity(history)?;
    let tip = history.tip.to_hex();
    history.conn.execute(
        "INSERT OR IGNORE INTO views(tip,cutoff,created,updated) VALUES(?1,?2,?3,?3)",
        params![tip.as_str(), time - 2 * 365 * 86400, time],
    )?;
    history.conn.execute(
        "UPDATE views SET updated=?2 WHERE tip=?1 AND complete=1",
        params![tip.as_str(), time],
    )?;
    Ok(())
}

pub(super) fn initialize(conn: &Connection, repository: &GitRepository) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_millis(250))?;
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA cache_size=-4096;
        PRAGMA max_page_count=524288; PRAGMA wal_autocheckpoint=1024;
        CREATE TABLE IF NOT EXISTS identity(common_dir TEXT NOT NULL,legacy_cleared INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS commits(oid TEXT PRIMARY KEY,parent TEXT,time INTEGER NOT NULL,summary TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS views(tip TEXT PRIMARY KEY,cutoff INTEGER NOT NULL,created INTEGER NOT NULL,updated INTEGER NOT NULL,visited INTEGER NOT NULL DEFAULT 0,complete INTEGER NOT NULL DEFAULT 0,boundary TEXT NOT NULL DEFAULT 'pending',failure TEXT,last_oid TEXT);
        CREATE TABLE IF NOT EXISTS changes(before_oid TEXT NOT NULL,after_oid TEXT NOT NULL,payload TEXT NOT NULL,PRIMARY KEY(before_oid,after_oid));")?;
    let identity = tp_kernel::path_codec::encode_path(&repository.common_dir);
    let previous: Option<String> = conn
        .query_row("SELECT common_dir FROM identity", [], |r| r.get(0))
        .optional()?;
    if !previous.as_ref().is_none_or(|p| p == &identity) {
        return Err(coded!(
            HistoryCacheMismatch,
            "cache belongs to another Git common directory"
        )
        .into());
    }
    if previous.is_none() {
        conn.execute("INSERT INTO identity(common_dir) VALUES(?1)", [identity])?;
    }
    Ok(())
}

/// Returns an older build's database space; the caller holds the publication lease.
pub(super) fn reclaim_legacy_database(conn: &Connection, cache: &std::path::Path) -> Result<()> {
    let cleared: bool =
        conn.query_row("SELECT legacy_cleared FROM identity", [], |row| row.get(0))?;
    if legacy_database::clear(cache, cleared) && !cleared {
        conn.execute("UPDATE identity SET legacy_cleared=1", [])?;
    }
    Ok(())
}

pub(super) fn status(history: &History) -> Result<Value> {
    let tip = history.tip.to_hex();
    let row = history
        .conn
        .query_row(
            "SELECT cutoff,visited,complete,boundary,failure FROM views WHERE tip=?1",
            [tip.as_str()],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)? as usize,
                    r.get::<_, bool>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?;
    let (cutoff, visited, complete, boundary, failure) = row.unwrap_or((
        tp_index::results::now() - 2 * 365 * 86400,
        0,
        false,
        "pending".into(),
        None,
    ));
    Ok(
        json!({"tip":history.tip,"cutoff":cutoff,"max_visited":MAX_COMMITS,"visited":visited,"complete":complete,"coverage":boundary,"failure":failure,"traversal":"first_parent","changes":"computed_on_demand","source_archive":false,"worker_running":history_worker::is_running(&history.cache).unwrap_or(false)}),
    )
}

pub(super) fn index(history: &mut History) -> Result<Value> {
    let _writer = write_lease(&history.cache)?;
    let time = tp_index::results::now();
    prune_expired_views(&history.conn, time)?;
    let tip = history.tip.to_hex();
    history.conn.execute(
        "INSERT OR IGNORE INTO views(tip,cutoff,created,updated) VALUES(?1,?2,?3,?3)",
        params![tip.as_str(), time - 2 * 365 * 86400, time],
    )?;
    history.conn.execute(
        "UPDATE views SET updated=?2 WHERE tip=?1",
        params![tip.as_str(), time],
    )?;
    let result = index_batch(history);
    if let Err(error) = result {
        let category = if error.is_resource_limited() {
            "resource_limited"
        } else {
            "unavailable"
        };
        history.conn.execute(
            "UPDATE views SET failure=?2,boundary=?2,updated=?3 WHERE tip=?1",
            params![tip.as_str(), category, time],
        )?;
    }
    status(history)
}

struct BatchCommitPlan<'a> {
    tip: &'a str,
    /// Commits visited once this batch is stored.
    visited: usize,
    /// Leading rows of the batch to store; one more may only prove a longer path.
    count: usize,
    finished: bool,
    boundary: &'static str,
    /// Parent of the last row when Git hides it behind a shallow boundary.
    last_parent_hex: Option<&'a str>,
}

fn persist_batch(
    conn: &mut Connection,
    fields: &[&[u8]],
    plan: &BatchCommitPlan<'_>,
) -> Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut last_oid = plan.tip;
    for (index, row) in fields
        .as_chunks::<4>()
        .0
        .iter()
        .take(plan.count)
        .enumerate()
    {
        let oid = std::str::from_utf8(row[0])?;
        GitOid::parse(oid)?;
        let parent = std::str::from_utf8(row[1])?
            .split_whitespace()
            .next()
            .or_else(|| {
                (index + 1 == plan.count)
                    .then_some(plan.last_parent_hex)
                    .flatten()
            });
        let timestamp: i64 = std::str::from_utf8(row[2])?.parse()?;
        let summary = String::from_utf8_lossy(row[3]);
        tx.execute(
            "INSERT OR IGNORE INTO commits VALUES(?1,?2,?3,?4)",
            params![oid, parent, timestamp, summary],
        )?;
        last_oid = oid;
    }
    tx.execute(
        "UPDATE views SET visited=?2,complete=?3,boundary=?4,updated=?5,last_oid=?6,failure=NULL WHERE tip=?1",
        params![
            plan.tip,
            plan.visited as i64,
            plan.finished,
            plan.boundary,
            tp_index::results::now(),
            last_oid
        ],
    )?;
    tx.commit()?;
    Ok(())
}

/// First-parent log records from `start`, as NUL-separated fields in groups of four.
fn read_log(history: &History, start: &str, max: usize) -> Result<Vec<u8>> {
    let max = max.to_string();
    Ok(history.repository.run(&[
        "log",
        "--first-parent",
        "--no-decorate",
        "-z",
        "--format=%H%x00%P%x00%ct%x00%<(256,trunc)%s",
        "--max-count",
        &max,
        start,
        "--",
    ])?)
}

/// Extends the captured tip's view by one batch. The batch starts at the last visited
/// commit, moved past every ancestor another view already recorded, and reads that
/// commit again: its log shows whether the path ends there.
fn index_batch(history: &mut History) -> Result<()> {
    let tip = history.tip.to_hex();
    let (visited, complete, last_oid): (usize, bool, Option<String>) = history.conn.query_row(
        "SELECT visited,complete,last_oid FROM views WHERE tip=?1",
        [tip.as_str()],
        |r| Ok((r.get::<_, i64>(0)? as usize, r.get(1)?, r.get(2)?)),
    )?;
    if complete {
        return Ok(());
    }
    capacity(history)?;
    let resume = last_oid.unwrap_or_else(|| tip.to_string());
    let resume_depth = visited.saturating_sub(1);
    let log_limit = |depth: usize| 129.min(MAX_COMMITS - depth + 1);
    let recorded = commit_chain::recorded_end(&history.conn, &resume, MAX_COMMITS - resume_depth)?
        .filter(|(_, distance)| *distance > 0)
        .and_then(|(oid, distance)| {
            let depth = resume_depth + distance;
            // Recorded commits may be gone from a repository made shallower.
            let bytes = read_log(history, &oid, log_limit(depth)).ok()?;
            Some((bytes, depth))
        });
    let (bytes, depth) = match recorded {
        Some(recorded) => recorded,
        None => (
            read_log(history, &resume, log_limit(resume_depth))?,
            resume_depth,
        ),
    };
    let fields = bytes.split(|b| *b == 0).collect::<Vec<_>>();
    if !(fields.len() % 4 == 1 && fields.last() == Some(&&b""[..])) {
        return Err(coded!(HistoryUnavailable, "malformed commit traversal").into());
    }
    let total = fields.len() / 4;
    let count = 128.min(total).min(MAX_COMMITS - depth);
    let end = depth + count;
    let finished = count == total || end == MAX_COMMITS;
    let shallow = history
        .repository
        .run(&["rev-parse", "--is-shallow-repository"])?
        == b"true\n";
    let last_parent = if shallow && finished && count == total && total > 0 {
        commands::first_parent(
            history,
            &GitOid::parse(std::str::from_utf8(fields[(total - 1) * 4])?)?,
        )?
    } else {
        None
    };
    let boundary = if !finished {
        "indexing"
    } else if end == MAX_COMMITS && total > count {
        "depth_limited"
    } else if last_parent.is_some() {
        "shallow_boundary"
    } else {
        "root"
    };
    let last_parent_hex = last_parent.as_ref().map(GitOid::to_hex);
    persist_batch(
        &mut history.conn,
        &fields,
        &BatchCommitPlan {
            tip: tip.as_str(),
            visited: end,
            count,
            finished,
            boundary,
            last_parent_hex: last_parent_hex.as_deref(),
        },
    )
}

#[cfg(test)]
mod tests;
