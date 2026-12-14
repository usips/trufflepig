//! Parses board commands, including inbox and local commit ingestion.
#[cfg(test)]
mod tests;

use super::{
    BoardCommand, BoardTextPayload, board_read_parser,
    board_syntax_validation::{check_flags, fixed_words, optional_text, word},
    board_task_claim_parser::{parse_claim, parse_task},
};
use crate::{board_grammar::BoardArguments, board_transport_error::Result};
use tp_board_domain::{
    board_ids::{BoardRef, EntryId, EventSeq, PlanRevision},
    board_protocol::{BoardOp, ReadScope},
    board_vocabulary::{EntryText, PlanText, PlanTitle},
};
use tp_kernel::coded_error::CodedContext;
use tp_kernel::request_context::HarnessLabel;

#[expect(
    clippy::too_many_lines,
    reason = "exhaustive board CLI subcommand parser dispatch"
)]
pub(super) fn parse_board(
    options: &BoardArguments,
    payload: &BoardTextPayload,
) -> Result<BoardCommand> {
    let words = &options.words;
    let verb = words.get(1).map(String::as_str).unwrap_or("inbox");
    if let Some(op) = board_read_parser::parse_read(options, payload)? {
        return Ok(BoardCommand::Op(Box::new(op)));
    }
    if let Some(op) = super::board_v10_parser::parse_v10(options, payload, verb)? {
        return Ok(BoardCommand::Op(Box::new(op)));
    }
    let op = match verb {
        "web" => {
            check_flags(options, &[])?;
            fixed_words(options, 2, 3, "board web [P7|P7@12|E512]")?;
            let target = words
                .get(2)
                .map(|value| value.parse::<BoardRef>())
                .transpose()?;
            if let Some(target) = &target {
                target.validate()?;
                if !matches!(
                    target,
                    BoardRef::Plan(_) | BoardRef::Revision(_) | BoardRef::Entry(_)
                ) {
                    return Err(coded!(
                        InvalidReference,
                        "web requires a plan, revision, or entry"
                    )
                    .into());
                }
            }
            return Ok(BoardCommand::Web { target });
        }
        "inbox" => return parse_inbox(options, 2),
        "new" => {
            check_flags(options, &["body", "text"])?;
            BoardOp::New {
                title: PlanTitle::new(payload.text.clone())?,
                body: PlanText::new(payload.body.clone().unwrap_or_default())?,
                repo_key: None,
            }
        }
        "task" => parse_task(options, payload)?,
        "claim" => parse_claim(options, payload)?,
        "transfer" => {
            check_flags(options, &["text"])?;
            BoardOp::TaskTransfer {
                task: word(options, 2, "board transfer P7.3 P8 NOTE...")?.parse()?,
                destination: word(options, 3, "board transfer P7.3 P8 NOTE...")?.parse()?,
                note: EntryText::new(payload.text.clone())?,
            }
        }
        "close" | "reopen" => {
            check_flags(options, &["text"])?;
            let plan = word(options, 2, "board close|reopen P7 NOTE...")?.parse()?;
            let note = EntryText::new(payload.text.clone())?;
            if verb == "close" {
                BoardOp::PlanClose { plan, note }
            } else {
                BoardOp::PlanReopen { plan, note }
            }
        }
        "propose" | "edit" => {
            if verb == "propose" {
                check_flags(options, &["body", "text", "supersedes"])?;
            } else {
                check_flags(options, &["body", "text"])?;
            }
            let base = word(options, 2, "board propose|edit P7@12 --body FILE SUMMARY")?
                .parse::<PlanRevision>()?;
            let body = PlanText::new(payload.body.clone().with_coded_context(|| {
                coded!(InvalidBody, "propose and edit require --body FILE")
            })?)?;
            let summary = EntryText::new(payload.text.clone())?;
            if verb == "propose" {
                BoardOp::Propose {
                    base,
                    body,
                    summary,
                    supersedes: options
                        .board
                        .supersedes
                        .as_deref()
                        .map(str::parse::<EntryId>)
                        .transpose()?,
                }
            } else {
                BoardOp::Edit {
                    base,
                    body,
                    summary,
                }
            }
        }
        "accept" | "reject" => {
            check_flags(options, &["text"])?;
            let syntax = if verb == "accept" {
                "board accept E485 [NOTE...]"
            } else {
                "board reject E485 REASON..."
            };
            let proposal = word(options, 2, syntax)?.parse::<EntryId>()?;
            if verb == "accept" {
                BoardOp::Accept {
                    proposal,
                    note: optional_text(&payload.text)?,
                }
            } else {
                if payload.text.trim().is_empty() {
                    return Err(coded!(
                        Usage,
                        "board reject requires a non-blank reason; usage: board reject E485 REASON..."
                    )
                    .into());
                }
                BoardOp::Reject {
                    proposal,
                    reason: EntryText::new(payload.text.clone())?,
                }
            }
        }
        "review" => {
            check_flags(options, &[])?;
            fixed_words(options, 3, 4, "board review P7@12 [AGENT]")?;
            BoardOp::Review {
                base: word(options, 2, "board review P7@12 [AGENT]")?.parse::<PlanRevision>()?,
                agent: words
                    .get(3)
                    .map(|value| HarnessLabel::parse(value))
                    .transpose()?,
            }
        }
        "ingest" => {
            check_flags(options, &[])?;
            fixed_words(options, 2, 2, "board ingest")?;
            return Ok(BoardCommand::Ingest);
        }
        "link" | "unlink" => {
            check_flags(options, &[])?;
            let syntax = if verb == "link" {
                "board link OID P7.3"
            } else {
                "board unlink OID P7.3"
            };
            fixed_words(options, 4, 4, syntax)?;
            let oid = tp_kernel::identity::GitOid::parse(word(options, 2, syntax)?)?;
            let task = word(options, 3, syntax)?.parse()?;
            if verb == "link" {
                BoardOp::LinkCommit {
                    oid,
                    task,
                    resolution: None,
                }
            } else {
                BoardOp::UnlinkCommit { oid, task }
            }
        }
        value if value.parse::<u64>().is_ok() => return parse_inbox(options, 1),
        _ => {
            return Err(coded!(
                Usage,
                concat!(
                    "board hello|inbox|show|done|feed|attention|history|search|web|claim|post|task|propose",
                    "|review|accept|reject|edit|new|ingest|link|unlink|grant|revoke|bye|pending|worker|projects|transfer|close|reopen"
                )
            )
            .into());
        }
    };
    Ok(BoardCommand::Op(Box::new(op)))
}

fn parse_inbox(options: &BoardArguments, index: usize) -> Result<BoardCommand> {
    check_flags(options, &["wait", "all", "project"])?;
    let minimum = if options.words.len() == 1 { 1 } else { index };
    fixed_words(
        options,
        minimum,
        index + 1,
        "board [inbox] [SEQ] [--wait] [--all|--project NAME|ID]",
    )?;
    let after = options
        .words
        .get(index)
        .map(|value| value.parse::<EventSeq>())
        .transpose()?;
    Ok(BoardCommand::Op(Box::new(BoardOp::Inbox {
        scope: ReadScope::All,
        after,
        limit: options.limit,
    })))
}
