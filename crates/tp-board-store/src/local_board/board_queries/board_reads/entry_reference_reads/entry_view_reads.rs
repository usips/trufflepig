//! Actionable entry detail views, backreference pages, and proposal metadata.

use super::{
    BoardError, BoardErrorCode, Connection, EntryCapabilities, EntryCursor, EntryId, EntryKind,
    EntryRecord, EntryState, EntryView, OPEN_QUESTION, PlanId, PlanText, ProposalRecord,
    ProposalState, WriteContext, entries, entry, invalid, linked_commit_for_entry, plan,
    row_number, sql_error, sql_number, sqlite_u64,
};

struct BackrefPage {
    records: Vec<EntryRecord>,
    omitted: usize,
    next_after: Option<EntryCursor>,
}

pub(in crate::local_board) fn entry_view(
    conn: &Connection,
    ctx: &WriteContext,
    id: EntryId,
) -> Result<EntryView, BoardError> {
    let entry = entry(conn, id)?;
    let reference = id.to_string();
    let replies = read_entry_backrefs(conn, &reference, true)?;
    let backrefs = read_entry_backrefs(conn, &reference, false)?;
    let proposal = read_entry_proposal(conn, id)?;
    let authority = entry
        .plan
        .map(|plan| crate::local_board::can_accept(conn, &ctx.actor, plan))
        .transpose()?
        .unwrap_or(false);
    let can_decide = authority
        && proposal
            .as_ref()
            .is_some_and(|proposal| proposal.state == ProposalState::Open);
    let can_supersede = authority
        || (entry.actor.user == ctx.actor.user && entry.actor.harness == ctx.actor.harness);
    let can_answer = conn
        .query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM entries e WHERE e.id=?1 AND ({OPEN_QUESTION}))"),
            [sql_number(id.get())],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let feedback_authority =
        crate::local_board::board_writes::feedback_entries::can_manage_feedback(
            conn, &ctx.actor, &entry, ctx.now,
        )?;
    let can_triage = feedback_authority
        && matches!(
            entry.state,
            Some(EntryState::Feedback(
                tp_board_domain::board_vocabulary::FeedbackState::Open
            ))
        );
    let can_close = feedback_authority
        && matches!(entry.state, Some(EntryState::Feedback(state)) if !state.is_closed());
    let plan_head_revision = entry
        .plan
        .map(|id| plan(conn, id).map(|record| record.head_revision))
        .transpose()?;
    let feedback = if entry.kind == EntryKind::Feedback {
        Some(
            crate::local_board::board_queries::collection_reads::feedback_record(
                conn,
                entry.clone(),
            )?,
        )
    } else {
        None
    };
    let linked_commit = linked_commit_for_entry(conn, id)?;
    Ok(EntryView {
        entry,
        replies: replies.records,
        replies_omitted: replies.omitted,
        backrefs: backrefs.records,
        backrefs_omitted: backrefs.omitted,
        replies_next_after: replies.next_after,
        backrefs_next_after: backrefs.next_after,
        through: crate::local_board::max_seq(conn)?,
        proposal,
        feedback,
        linked_commit,
        capabilities: EntryCapabilities::NONE
            .with_decide(can_decide)
            .with_supersede(can_supersede)
            .with_answer(can_answer)
            .with_triage(can_triage)
            .with_close(can_close),
        plan_head_revision,
    })
}

fn read_entry_backrefs(
    conn: &Connection,
    reference: &str,
    answers_only: bool,
) -> Result<BackrefPage, BoardError> {
    let kind = if answers_only {
        " AND e.kind='answer'"
    } else {
        ""
    };
    let predicate =
        format!("entry_refs r JOIN entries e ON e.id=r.entry_id WHERE r.target=?1{kind}");
    let total: i64 = conn
        .query_row(
            &format!("SELECT count(*) FROM {predicate}"),
            [reference],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let records = entries(
        conn,
        &format!("SELECT e.id FROM {predicate} ORDER BY e.seq,e.id LIMIT 20"),
        [reference],
    )?;
    let omitted = usize::try_from(total)
        .map_err(|_| {
            invalid(
                BoardErrorCode::BoardUnavailable,
                "invalid backreference count",
            )
        })?
        .saturating_sub(records.len());
    let next_after = if omitted == 0 {
        None
    } else {
        records.last().map(|record| EntryCursor {
            seq: record.seq,
            entry: record.id,
        })
    };
    Ok(BackrefPage {
        records,
        omitted,
        next_after,
    })
}

fn read_entry_proposal(
    conn: &Connection,
    id: EntryId,
) -> Result<Option<ProposalRecord>, BoardError> {
    let mut statement = conn
        .prepare(concat!(
            "SELECT p.plan_id,p.base_revision,t.body,p.state,p.decision_entry,p.result_revision,",
            "p.base_revision<plan.head_revision FROM proposals p JOIN texts t ON t.hash=p.text_hash ",
            "JOIN plans plan ON plan.id=p.plan_id WHERE p.entry_id=?1"
        ))
        .map_err(sql_error)?;
    let mut rows = statement.query([sql_number(id.get())]).map_err(sql_error)?;
    let Some(row) = rows.next().map_err(sql_error)? else {
        return Ok(None);
    };
    Ok(Some(ProposalRecord {
        entry: id,
        plan: PlanId::new(row_number(row, 0).map_err(sql_error)?).map_err(BoardError::from)?,
        base_revision: row_number(row, 1).map_err(sql_error)?,
        body: PlanText::new(row.get::<_, String>(2).map_err(sql_error)?)
            .map_err(BoardError::from)?,
        state: row
            .get::<_, String>(3)
            .map_err(sql_error)?
            .parse()
            .map_err(BoardError::from)?,
        decision_entry: row
            .get::<_, Option<i64>>(4)
            .map_err(sql_error)?
            .map(sqlite_u64)
            .transpose()?
            .map(EntryId::new)
            .transpose()
            .map_err(BoardError::from)?,
        result_revision: row
            .get::<_, Option<i64>>(5)
            .map_err(sql_error)?
            .map(sqlite_u64)
            .transpose()?,
        stale_base: row.get(6).map_err(sql_error)?,
    }))
}
