//! When views are created, renewed, and dropped.
use super::capacity;
use crate::{GitOid, History, Result};
use rusqlite::{OptionalExtension, params};

/// Views no request renewed for this long are dropped.
pub(super) const VIEW_RETENTION_SECONDS: i64 = 30 * 86400;

/// A view in use moves its timestamp at most this often, so a worker whose tips are
/// complete writes nothing in between, and far more often than views expire.
pub(super) const VIEW_RENEWAL_SECONDS: i64 = 86400;

/// Drops expired views other than the captured tip's. Runs before every capacity
/// check: a database filled by expired views must be able to accept the next one.
fn prune_expired_views(history: &History, now: i64) -> Result<()> {
    history.conn.execute(
        "DELETE FROM views WHERE updated<?1 AND tip<>?2",
        params![now - VIEW_RETENTION_SECONDS, history.tip.to_hex().as_str()],
    )?;
    Ok(())
}

/// Records the captured tip's view, or marks it as still in use, if there is room.
pub(crate) fn schedule(history: &History) -> Result<()> {
    let time = tp_index::results::now();
    prune_expired_views(history, time)?;
    if !renew_view(history, time)? {
        capacity(history)?;
        insert_view(history, time)?;
    }
    Ok(())
}

/// `schedule` for a caller that indexes at once: the view it leaves records a full
/// database as its failure.
pub(super) fn ensure_view(history: &History) -> Result<()> {
    let time = tp_index::results::now();
    prune_expired_views(history, time)?;
    if !renew_view(history, time)? {
        insert_view(history, time)?;
    }
    Ok(())
}

/// Whether the captured tip has a view, whose timestamp then moves if it is due.
fn renew_view(history: &History, time: i64) -> Result<bool> {
    let tip = history.tip.to_hex();
    let updated: Option<i64> = history
        .conn
        .query_row(
            "SELECT updated FROM views WHERE tip=?1",
            [tip.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    if updated.is_some_and(|updated| updated < time - VIEW_RENEWAL_SECONDS) {
        history.conn.execute(
            "UPDATE views SET updated=?2 WHERE tip=?1",
            params![tip.as_str(), time],
        )?;
    }
    Ok(updated.is_some())
}

fn insert_view(history: &History, time: i64) -> Result<()> {
    history.conn.execute(
        "INSERT INTO views(tip,cutoff,created,updated) VALUES(?1,?2,?3,?3)",
        params![history.tip.to_hex().as_str(), time - 2 * 365 * 86400, time],
    )?;
    Ok(())
}

/// The incomplete view extended least recently that `skip` does not exclude.
pub(crate) fn next_pending(
    history: &History,
    skip: impl Fn(&GitOid) -> bool,
) -> Result<Option<GitOid>> {
    let mut statement = history
        .conn
        .prepare_cached("SELECT tip FROM views WHERE complete=0 ORDER BY updated,created,tip")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let tip = GitOid::parse(row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?)?;
        if !skip(&tip) {
            return Ok(Some(tip));
        }
    }
    Ok(None)
}
