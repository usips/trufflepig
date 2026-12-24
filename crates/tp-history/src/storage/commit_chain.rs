//! First-parent paths derived from `commits.parent`. A commit's first parent never
//! changes, so a view stores only its tip and how many commits it visited, and
//! tips that share ancestors share their rows.
use crate::Result;
use rusqlite::{Connection, OptionalExtension, params};

/// The recorded commits from `?1` towards the root, at most `?2` of them. `CROSS
/// JOIN` keeps the path outermost, so each step is one primary-key lookup.
macro_rules! chain_query {
    ($select:literal) => {
        concat!(
            "WITH RECURSIVE chain(oid,parent,time,depth) AS (
                 SELECT oid,parent,time,0 FROM commits WHERE oid=?1 AND ?2>0
                 UNION ALL
                 SELECT c.oid,c.parent,c.time,chain.depth+1
                 FROM chain CROSS JOIN commits c ON c.oid=chain.parent
                 WHERE chain.depth+1<?2) ",
            $select
        )
    };
}

/// One commit of a view, newest first.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ViewCommit {
    pub oid: String,
    pub parent: Option<String>,
    /// Whether the commit is as recent as the view's cutoff.
    pub eligible: bool,
}

/// The oldest recorded commit reachable from `from`, and its distance from it;
/// `None` when `from` itself is not recorded.
pub(super) fn recorded_end(
    conn: &Connection,
    from: &str,
    limit: usize,
) -> Result<Option<(String, usize)>> {
    Ok(conn
        .prepare_cached(chain_query!(
            "SELECT oid,depth FROM chain ORDER BY depth DESC LIMIT 1"
        ))?
        .query_row(params![from, limit as i64], |row| {
            Ok((row.get(0)?, row.get::<_, i64>(1)? as usize))
        })
        .optional()?)
}

/// Commits of `tip`'s view from `from`, or from the tip, at most `limit` of them.
/// `None` when the view does not contain `from`.
pub(crate) fn view_commits(
    conn: &Connection,
    tip: &str,
    from: Option<&str>,
    limit: usize,
) -> Result<Option<Vec<ViewCommit>>> {
    let view: Option<(i64, usize)> = conn
        .query_row(
            "SELECT cutoff,visited FROM views WHERE tip=?1",
            [tip],
            |row| Ok((row.get(0)?, row.get::<_, i64>(1)? as usize)),
        )
        .optional()?;
    let (cutoff, visited) = view.unwrap_or((0, 0));
    let depth = match from {
        None => Some(0),
        Some(from) => conn
            .prepare_cached(chain_query!("SELECT depth FROM chain WHERE oid=?3"))?
            .query_row(params![tip, visited as i64, from], |row| {
                row.get::<_, i64>(0)
            })
            .optional()?
            .map(|depth| depth as usize),
    };
    let Some(depth) = depth else {
        return Ok(None);
    };
    let limit = limit.min(visited.saturating_sub(depth));
    let mut statement = conn.prepare_cached(chain_query!(
        "SELECT oid,parent,time>=?3 FROM chain ORDER BY depth"
    ))?;
    let commits = statement
        .query_map(params![from.unwrap_or(tip), limit as i64, cutoff], |row| {
            Ok(ViewCommit {
                oid: row.get(0)?,
                parent: row.get(1)?,
                eligible: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some(commits))
}

#[cfg(test)]
mod tests;
