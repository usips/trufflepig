//! Authorized acceptance or rejection of plan proposals.

use super::{
    BoardError, BoardErrorCode, BoardReply, EntryId, EntryKind, EntryText, PlanRevision,
    RevisionSource, Transaction, WriteContext, advance_head, insert_event, insert_revision,
    invalid, mutation_entry, params, proposal_data, require_authority, sql_error, sql_number,
};

pub(in crate::local_board) fn accept(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    proposal: EntryId,
    note: Option<&EntryText>,
) -> Result<BoardReply, BoardError> {
    let (plan, base, body, state, author) = proposal_data(tx, proposal)?;
    let decision_ctx = ctx.with_authority(require_authority(tx, ctx, plan)?);
    if state != "open" {
        return Err(invalid(
            BoardErrorCode::InvalidState,
            format!("proposal {proposal} is {state}"),
        ));
    }
    let base =
        tp_board_domain::board_ids::PlanRevision::new(plan, base).map_err(BoardError::from)?;
    advance_head(tx, base)?;
    let next_revision = base.revision.get() + 1;
    let summary = note.map_or_else(|| format!("accepted {proposal}"), |n| n.as_str().to_owned());
    let event_summary =
        decision_summary("accepted", proposal, &author, note.map(EntryText::as_str));
    let entry = mutation_entry(
        tx,
        &decision_ctx,
        plan,
        EntryKind::Accept,
        &summary,
        None,
        Some(proposal),
    )?;
    insert_revision(
        tx,
        &decision_ctx,
        plan,
        next_revision,
        &body,
        RevisionSource::Accept,
        entry,
    )?;
    tx.execute(
        "UPDATE proposals SET state='accepted',decision_entry=?1,result_revision=?2 WHERE entry_id=?3",
        params![
            sql_number(entry.get()),
            sql_number(next_revision),
            sql_number(proposal.get())
        ],
    )
    .map_err(sql_error)?;
    tx.execute(
        "UPDATE entries SET state='accepted' WHERE id=?1",
        [sql_number(proposal.get())],
    )
    .map_err(sql_error)?;
    insert_event(
        tx,
        &decision_ctx,
        Some(plan),
        EntryKind::Accept,
        &entry.to_string(),
        None,
        &event_summary,
    )?;
    Ok(decision_ctx.change_reply(
        entry,
        Some(plan),
        Some(PlanRevision::new(plan, next_revision).map_err(BoardError::from)?),
        None,
    ))
}

pub(in crate::local_board) fn reject(
    tx: &Transaction<'_>,
    ctx: &WriteContext,
    proposal: EntryId,
    reason: &EntryText,
) -> Result<BoardReply, BoardError> {
    let (plan, _, _, state, author) = proposal_data(tx, proposal)?;
    let decision_ctx = ctx.with_authority(require_authority(tx, ctx, plan)?);
    if state != "open" {
        return Err(invalid(
            BoardErrorCode::InvalidState,
            format!("proposal {proposal} is {state}"),
        ));
    }
    let event_summary = decision_summary("rejected", proposal, &author, Some(reason.as_str()));
    let entry = mutation_entry(
        tx,
        &decision_ctx,
        plan,
        EntryKind::Reject,
        reason.as_str(),
        None,
        Some(proposal),
    )?;
    tx.execute(
        "UPDATE proposals SET state='rejected',decision_entry=?1 WHERE entry_id=?2",
        params![sql_number(entry.get()), sql_number(proposal.get())],
    )
    .map_err(sql_error)?;
    tx.execute(
        "UPDATE entries SET state='rejected' WHERE id=?1",
        [sql_number(proposal.get())],
    )
    .map_err(sql_error)?;
    insert_event(
        tx,
        &decision_ctx,
        Some(plan),
        EntryKind::Reject,
        &entry.to_string(),
        None,
        &event_summary,
    )?;
    Ok(decision_ctx.change_reply(entry, Some(plan), None, None))
}

fn decision_summary(action: &str, proposal: EntryId, author: &str, detail: Option<&str>) -> String {
    let prefix = format!("{action} {proposal} by {author}");
    let Some(detail) = detail else {
        return prefix;
    };
    let limit = tp_board_domain::board_vocabulary::ENTRY_TEXT_LIMIT;
    let available = limit.saturating_sub(prefix.len() + 2);
    let truncated = detail.len() > available;
    let mut end = detail
        .len()
        .min(available.saturating_sub(usize::from(truncated) * 3));
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    let mut summary = String::with_capacity(prefix.len() + 2 + end + usize::from(truncated) * 3);
    summary.push_str(&prefix);
    summary.push_str(": ");
    summary.push_str(&detail[..end]);
    if truncated {
        summary.push_str("...");
    }
    summary
}
