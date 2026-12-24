//! Repository identity registration and checkout scan state.

use rusqlite::Connection;

use super::{
    BoardActor, BoardError, BoardErrorCode, BoardReply, BoardResult, OptionalExtension, Path,
    RepoKey, RepoRegistration, Transaction, WriteContext, invalid, params, require_plan, sql_error,
    sql_number,
};

/// The registration as storage binds it: a known host and common directory keep
/// their identity and roots unless the live roots prove another repository.
fn effective_registration(
    conn: &Connection,
    actor: &BoardActor,
    registration: &RepoRegistration,
) -> Result<RepoRegistration, BoardError> {
    if registration.host != actor.host {
        return Err(invalid(
            BoardErrorCode::InvalidActor,
            "repository path host differs from actor host",
        ));
    }
    if let Some(plan) = registration.plan_id {
        require_plan(conn, plan)?;
    }
    let mut registration = registration.clone();
    let prior: Option<(String, String)> = conn.query_row(
        "SELECT repo_key,root_commits_json FROM repo_paths WHERE host=?1 AND common_dir=?2 ORDER BY rowid LIMIT 1",
        params![registration.host, registration.common_dir.to_string_lossy().as_ref()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(sql_error)?;
    if let Some((key, roots)) = prior {
        let roots: Vec<tp_kernel::identity::GitOid> = serde_json::from_str(&roots)
            .map_err(|error| invalid(BoardErrorCode::BoardUnavailable, error.to_string()))?;
        let initial_key: RepoKey = key.parse().map_err(BoardError::from)?;
        if let Some(configured) = &registration.origin_override
            && configured != &initial_key
        {
            return Err(invalid(
                BoardErrorCode::InvalidOptions,
                format!(
                    "origin override {configured} conflicts with registered repository identity {initial_key}"
                ),
            ));
        }
        let rekeyed = registration.origin_override.is_none()
            && crate::repo_identity::root_sets_diverged(&roots, &registration.root_commits);
        if !rekeyed {
            registration.repo_key = initial_key;
            if !roots.is_empty() {
                registration.root_commits = roots;
            }
        }
    }
    Ok(registration)
}

fn encoded_roots(registration: &RepoRegistration) -> Result<String, BoardError> {
    serde_json::to_string(&registration.root_commits)
        .map_err(|error| invalid(BoardErrorCode::InvalidBody, error.to_string()))
}

/// Answers a registration that would change no row; `None` needs [`register_repo`].
pub(in crate::local_board) fn settled_registration(
    conn: &Connection,
    actor: &BoardActor,
    registration: &RepoRegistration,
) -> Result<Option<BoardReply>, BoardError> {
    let registration = effective_registration(conn, actor, registration)?;
    let settled: bool = conn
        .query_row(
            concat!(
                "SELECT EXISTS(SELECT 1 FROM repos WHERE repo_key=?1 AND (?2 IS NULL OR origin_label=?2)) ",
                "AND EXISTS(SELECT 1 FROM repo_paths WHERE repo_key=?1 AND host=?3 AND common_dir=?4 ",
                "AND root_commits_json=?5 AND registration_error IS ?6) ",
                "AND (?7 IS NULL OR EXISTS(SELECT 1 FROM plan_repos WHERE plan_id=?7 AND repo_key=?1))"
            ),
            params![
                registration.repo_key.as_str(),
                registration.origin_label,
                registration.host,
                registration.common_dir.to_string_lossy().as_ref(),
                encoded_roots(&registration)?,
                registration.registration_error,
                registration.plan_id.map(|plan| sql_number(plan.get())),
            ],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    Ok(settled.then(|| registered(registration)))
}

fn registered(registration: RepoRegistration) -> BoardReply {
    BoardReply::new("local", BoardResult::Registered(Box::new(registration)))
}

pub(in crate::local_board) fn register_repo(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    registration: &RepoRegistration,
) -> Result<BoardReply, BoardError> {
    let registration = effective_registration(tx, &ctx.actor, registration)?;
    tx.execute(
        concat!(
            "INSERT INTO repos(repo_key,origin_label) VALUES(?1,?2) ON CONFLICT(repo_key) ",
            "DO UPDATE SET origin_label=COALESCE(excluded.origin_label,repos.origin_label)"
        ),
        params![registration.repo_key.as_str(), registration.origin_label],
    )
    .map_err(sql_error)?;
    tx.execute(
        "DELETE FROM repo_paths WHERE host=?1 AND common_dir=?2 AND repo_key<>?3",
        params![
            registration.host,
            registration.common_dir.to_string_lossy().as_ref(),
            registration.repo_key.as_str()
        ],
    )
    .map_err(sql_error)?;
    tx.execute(
        concat!(
            "INSERT INTO repo_paths(repo_key,host,common_dir,root_commits_json,registration_error) ",
            "VALUES(?1,?2,?3,?4,?5) ON CONFLICT(repo_key,host,common_dir) ",
            "DO UPDATE SET root_commits_json=excluded.root_commits_json,",
            "registration_error=excluded.registration_error"
        ),
        params![
            registration.repo_key.as_str(),
            registration.host,
            registration.common_dir.to_string_lossy().as_ref(),
            encoded_roots(&registration)?,
            registration.registration_error
        ],
    )
    .map_err(sql_error)?;
    if let Some(plan) = registration.plan_id {
        tx.execute(
            "INSERT OR IGNORE INTO plan_repos(plan_id,repo_key) VALUES(?1,?2)",
            params![sql_number(plan.get()), registration.repo_key.as_str()],
        )
        .map_err(sql_error)?;
    }
    Ok(registered(registration))
}

pub(in crate::local_board) fn forget_repo_path(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    repo_key: &RepoKey,
    host: &str,
    common_dir: &Path,
) -> Result<BoardReply, BoardError> {
    if host != ctx.actor.host {
        return Err(invalid(
            BoardErrorCode::InvalidActor,
            "repository path host differs from actor host",
        ));
    }
    tx.execute(
        "DELETE FROM repo_paths WHERE repo_key=?1 AND host=?2 AND common_dir=?3",
        params![
            repo_key.as_str(),
            host,
            common_dir.to_string_lossy().as_ref()
        ],
    )
    .map_err(sql_error)?;
    Ok(BoardReply::new("local", BoardResult::RepoPathForgotten))
}

pub(in crate::local_board) fn record_scan(
    tx: &Transaction<'_>,
    repo_key: &RepoKey,
    host: &str,
    common_dir: &Path,
    error: Option<&str>,
) -> Result<BoardReply, BoardError> {
    let updated = tx
        .execute(
            "UPDATE repo_paths SET scan_error=?4 WHERE repo_key=?1 AND host=?2 AND common_dir=?3",
            params![
                repo_key.as_str(),
                host,
                common_dir.to_string_lossy().as_ref(),
                error
            ],
        )
        .map_err(sql_error)?;
    if updated == 0 {
        return Err(invalid(
            BoardErrorCode::InvalidReference,
            "scan target is not registered",
        ));
    }
    Ok(BoardReply::new("local", BoardResult::ScanRecorded))
}
