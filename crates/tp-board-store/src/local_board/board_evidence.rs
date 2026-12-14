//! Typed entry and event persistence with plan authority checks.

use super::{
    AuthorityRole, AuthoritySource, BoardActor, BoardError, BoardErrorCode, BoardRecipient,
    BoardRef, Connection, EntryDraft, EntryId, EntryKind, PlanId, RepoKey, Transaction,
    WriteContext, extract_refs, invalid, params, row_number, sql_error, sql_number, sqlite_id,
};

pub(crate) fn insert_entry(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    entry: &EntryDraft,
) -> Result<EntryId, BoardError> {
    tp_board_domain::board_vocabulary::EntryText::new(entry.body.clone())
        .map_err(BoardError::from)?;
    let (authority_basis, authority_entry) = authority_audit_values(ctx.authority.as_ref())?;
    let id: u64 = tx
        .query_row(
            concat!(
                "INSERT INTO entries(plan_id,kind,body,to_whom,supersedes,actor_id,model,effort,",
                "repo_key,state,seq,created_at,origin_harness,origin_session,origin_ip,authority_basis,authority_entry) ",
                "VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17) ",
                "RETURNING id"
            ),
            params![
                entry.plan_id.map(|id| sql_number(id.get())),
                entry.kind.as_str(),
                entry.body,
                entry.to_whom.as_ref().map(BoardRecipient::as_str),
                entry.supersedes.map(|id| sql_number(id.get())),
                ctx.actor_id,
                ctx.model,
                ctx.effort,
                entry.repo_key.as_ref().map(RepoKey::as_str),
                entry.state,
                sql_number(ctx.seq.get()),
                ctx.now,
                ctx.origin.as_ref().map(|origin| origin.harness.as_str()),
                ctx.origin.as_ref().map(|origin| origin.session.as_str()),
                ctx.origin
                    .as_ref()
                    .and_then(|origin| origin.peer_ip.map(|ip| ip.to_string())),
                authority_basis,
                authority_entry
            ],
            |r| row_number(r, 0),
        )
        .map_err(sql_error)?;
    let id = EntryId::new(id).map_err(BoardError::from)?;
    for reference in extract_refs(&entry.body)
        .into_iter()
        .chain(entry.supersedes.map(BoardRef::Entry))
    {
        tx.execute(
            "INSERT OR IGNORE INTO entry_refs(entry_id,target) VALUES(?1,?2)",
            params![sql_number(id.get()), reference.to_string()],
        )
        .map_err(sql_error)?;
    }
    Ok(id)
}

pub(crate) fn insert_event(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    plan: Option<PlanId>,
    kind: EntryKind,
    subject: &str,
    to: Option<&BoardRecipient>,
    summary: &str,
) -> Result<(), BoardError> {
    tp_board_domain::board_vocabulary::EntryText::new(summary.to_owned())
        .map_err(BoardError::from)?;
    let (authority_basis, authority_entry) = authority_audit_values(ctx.authority.as_ref())?;
    tx.execute(
        concat!(
            "INSERT INTO events(seq,plan_id,kind,subject,to_whom,actor_id,summary,created_at,model,effort,",
            "origin_harness,origin_session,origin_ip,authority_basis,authority_entry) ",
            "VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)"
        ),
        params![
            sql_number(ctx.seq.get()),
            plan.map(|id| sql_number(id.get())),
            kind.as_str(),
            subject,
            to.map(BoardRecipient::as_str),
            ctx.actor_id,
            summary,
            ctx.now,
            ctx.model,
            ctx.effort,
            ctx.origin.as_ref().map(|origin| origin.harness.as_str()),
            ctx.origin.as_ref().map(|origin| origin.session.as_str()),
            ctx.origin
                .as_ref()
                .and_then(|origin| origin.peer_ip.map(|ip| ip.to_string())),
            authority_basis,
            authority_entry
        ],
    )
    .map_err(sql_error)?;
    Ok(())
}

pub(crate) fn can_accept(
    conn: &Connection,
    actor: &BoardActor,
    plan: PlanId,
) -> Result<bool, BoardError> {
    let now = super::unix_now()?;
    Ok(
        super::board_authority::authority_for(conn, actor, Some(plan), AuthorityRole::Decide, now)?
            .is_some(),
    )
}

fn authority_audit_values(
    source: Option<&AuthoritySource>,
) -> Result<(Option<&'static str>, Option<i64>), BoardError> {
    Ok(match source {
        Some(AuthoritySource::Owner) => (Some("owner"), None),
        Some(AuthoritySource::Grant(entry)) => (Some("grant"), Some(sqlite_id(entry.get())?)),
        Some(AuthoritySource::Reporter) => (Some("reporter"), None),
        Some(AuthoritySource::Creator) => (Some("creator"), None),
        Some(AuthoritySource::Stale) => (Some("stale"), None),
        Some(AuthoritySource::Holder) => (Some("holder"), None),
        Some(AuthoritySource::Delegator) => (Some("delegator"), None),
        None => (None, None),
    })
}

pub(crate) fn require_plan(conn: &Connection, plan: PlanId) -> Result<(), BoardError> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM plans WHERE id=?1)",
            [sql_number(plan.get())],
            |r| r.get(0),
        )
        .map_err(sql_error)?;
    if exists {
        Ok(())
    } else {
        Err(invalid(
            BoardErrorCode::InvalidReference,
            format!("unknown plan {plan}"),
        ))
    }
}
