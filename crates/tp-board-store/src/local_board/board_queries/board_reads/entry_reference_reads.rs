//! Stored entries, references, and actionable entry views.
mod entry_view_reads;
mod reminder_reads;

use super::recipient_predicates::{actor_origin_from_row, authority_from_row};
use super::{
    BoardError, BoardErrorCode, BoardRecipient, Connection, EntryCapabilities, EntryCursor,
    EntryId, EntryKind, EntryRecord, EntryState, EntryText, EntryView, EventSeq, FeedbackVia,
    OPEN_QUESTION, Params, PlanId, PlanText, ProposalRecord, ProposalState, ReadScope,
    WriteContext, actor_from_row, invalid, linked_commit_for_entry, params, plan, row_number,
    sql_error, sql_number, sqlite_u64,
};
pub(in crate::local_board) use entry_view_reads::entry_view;
pub(in crate::local_board) use reminder_reads::open_entries;
use reminder_reads::read_entry_refs;
#[cfg(test)]
pub(super) use reminder_reads::reminder_predicate;
use tp_board_domain::board_actor::claim_vendor;

pub(in crate::local_board) fn entry(
    conn: &Connection,
    id: EntryId,
) -> Result<EntryRecord, BoardError> {
    let mut statement = conn.prepare(
        concat!(
            "SELECT e.plan_id,e.kind,e.body,e.to_whom,e.supersedes,a.user,a.host,a.harness,a.session,",
            "e.model,e.effort,e.repo_key,coalesce(p.state,e.state),e.seq,e.created_at,e.via,",
            "e.origin_harness,e.origin_session,e.origin_ip,e.authority_basis,e.authority_entry ",
            "FROM entries e JOIN actors a ON a.id=e.actor_id LEFT JOIN proposals p ON p.entry_id=e.id WHERE e.id=?1"
        ),
    ).map_err(sql_error)?;
    let mut rows = statement.query([sql_number(id.get())]).map_err(sql_error)?;
    let row = rows.next().map_err(sql_error)?.ok_or_else(|| {
        invalid(
            BoardErrorCode::InvalidReference,
            format!("unknown entry {id}"),
        )
    })?;
    let kind: String = row.get(1).map_err(sql_error)?;
    let kind: EntryKind = kind.parse().map_err(BoardError::from)?;
    let to: Option<String> = row.get(3).map_err(sql_error)?;
    let repo_key: Option<String> = row.get(11).map_err(sql_error)?;
    let state: Option<String> = row.get(12).map_err(sql_error)?;
    let state = match (kind, state.as_deref()) {
        (EntryKind::Feedback, Some(state)) => Some(EntryState::Feedback(
            state.parse().map_err(BoardError::from)?,
        )),
        (EntryKind::Proposal, Some(state)) => Some(EntryState::Proposal(
            state.parse().map_err(BoardError::from)?,
        )),
        (_, None) => None,
        _ => {
            return Err(invalid(
                BoardErrorCode::BoardUnavailable,
                format!("invalid stored state for {id}"),
            ));
        }
    };
    let actor = actor_from_row(row, 5).map_err(sql_error)?;
    let model: Option<String> = row.get(9).map_err(sql_error)?;
    let record = EntryRecord {
        id,
        via: row
            .get::<_, Option<String>>(15)
            .map_err(sql_error)?
            .as_deref()
            .map(FeedbackVia::parse)
            .transpose()
            .map_err(|error| invalid(BoardErrorCode::BoardUnavailable, error.to_string()))?,
        plan: row
            .get::<_, Option<i64>>(0)
            .map_err(sql_error)?
            .map(sqlite_u64)
            .transpose()?
            .map(PlanId::new)
            .transpose()
            .map_err(BoardError::from)?,
        kind,
        body: EntryText::new(row.get::<_, String>(2).map_err(sql_error)?)
            .map_err(BoardError::from)?,
        to: to
            .as_deref()
            .map(BoardRecipient::parse)
            .transpose()
            .map_err(BoardError::from)?,
        supersedes: row
            .get::<_, Option<i64>>(4)
            .map_err(sql_error)?
            .map(sqlite_u64)
            .transpose()?
            .map(EntryId::new)
            .transpose()
            .map_err(BoardError::from)?,
        vendor: claim_vendor(&actor.harness, model.as_deref()),
        actor,
        model,
        effort: row.get(10).map_err(sql_error)?,
        repo_key: repo_key
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(BoardError::from)?,
        state,
        origin: actor_origin_from_row(row, 16, 17, 18)?,
        authority: authority_from_row(row, 19, 20)?,
        verdict: crate::local_board::board_queries::progress_reads::verdict_for_entry(conn, id)?,
        refs: read_entry_refs(conn, id)?,
        seq: EventSeq::new(row_number(row, 13).map_err(sql_error)?),
        created_at: row.get(14).map_err(sql_error)?,
    };
    Ok(record)
}

pub(in crate::local_board) fn entries(
    conn: &Connection,
    sql: &str,
    parameters: impl Params,
) -> Result<Vec<EntryRecord>, BoardError> {
    let mut statement = conn.prepare(sql).map_err(sql_error)?;
    let ids = statement
        .query_map(parameters, |row| row_number(row, 0))
        .map_err(sql_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql_error)?;
    ids.into_iter()
        .map(|id| entry(conn, EntryId::new(id).map_err(BoardError::from)?))
        .collect()
}
