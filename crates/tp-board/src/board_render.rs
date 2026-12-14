//! Complete-response board rendering, with prefix-only inbox acknowledgement.

mod render_budget;
mod render_diff;
mod render_entry;
mod render_inbox;
mod render_lines;
mod render_pending;
mod render_review;
mod render_scope_hints;
mod render_task;
mod search_render;
#[cfg(test)]
mod tests;

pub use render_budget::fit_items;
pub use render_review::render_review;

use render_budget::{
    BoardOmitted, committed_receipt, render_collections, render_complete, reply_plan, require_fits,
};
use render_diff::render_diff;
use render_entry::{render_entry, render_plan};
use render_inbox::render_inbox;
use render_lines::{cell, claim_line, diff_lines, entry_line, footer, lines_result, recipient};
use render_pending::render_pending;
use render_task::render_task;

use crate::board_transport_error::Result;
use tp_board_domain::{
    board_ids::EventSeq,
    board_protocol::{BOARD_API, BoardReply, BoardResult},
};
use tp_board_store::review_packet::assemble_review;
use tp_kernel::output_format::OutputFormat;
use tp_runtime::output::OutputBudget;

#[derive(Debug)]
pub struct RenderedBoard {
    pub text: String,
    pub acknowledge_seq: Option<EventSeq>,
}

pub fn render_reply(reply: &BoardReply, budget: &OutputBudget) -> Result<RenderedBoard> {
    render_cli_reply(reply, budget, None)
}

pub(crate) fn render_cli_reply(
    reply: &BoardReply,
    budget: &OutputBudget,
    project: Option<&str>,
) -> Result<RenderedBoard> {
    if reply.api != BOARD_API {
        return Err(coded!(
            BoardApiMismatch,
            "expected {BOARD_API}, received {}",
            reply.api
        )
        .into());
    }
    match &reply.result {
        BoardResult::Inbox(inbox) => render_inbox(reply, inbox, budget, project),
        BoardResult::Search(result) => search_render::render(reply, result, budget),
        BoardResult::Entry(view) => render_entry(reply, view, budget),
        BoardResult::Plan(view) => render_plan(reply, view, budget),
        BoardResult::TaskView(view) => render_task(reply, view, budget),
        BoardResult::Pending(pending) => render_pending(reply, pending, budget),
        BoardResult::Overview(_)
        | BoardResult::Attention(_)
        | BoardResult::Feed(_)
        | BoardResult::History(_)
        | BoardResult::Entries(_)
        | BoardResult::Tasks(_)
        | BoardResult::DoneTasks(_)
        | BoardResult::Claims(_)
        | BoardResult::Feedback(_) => render_collections(reply, budget, project),
        BoardResult::Review(evidence) => render_review(
            &assemble_review(
                evidence,
                evidence.agent.as_ref(),
                &[],
                Vec::new(),
                reply.warnings.clone(),
            ),
            budget,
            &reply.backend,
        ),
        BoardResult::Diff(diff) => render_diff(reply, diff, budget),
        _ => {
            let text = render_complete(reply, &BoardOmitted::default(), None, None, budget)?;
            let text = if budget.fits(&text) {
                text
            } else if let Some(receipt) = committed_receipt(&reply.result) {
                let hint = format!(
                    "mutation committed; do not repeat; inspect board show{} -b 1500",
                    reply_plan(reply).map_or_else(String::new, |plan| format!(" {plan}"))
                );
                if budget.format == OutputFormat::Json {
                    let result = if matches!(reply.result, BoardResult::Change(_)) {
                        Some(&reply.result)
                    } else {
                        None
                    };
                    budget.encode(&serde_json::json!({
                        "api": BOARD_API, "committed": true, "result": result, "receipt": receipt,
                        "warnings_omitted": reply.warnings.len(), "hint": hint
                    }))?
                } else {
                    format!("committed: {receipt}\nhint: {hint}\n")
                }
            } else {
                require_fits(text, budget)?
            };
            Ok(RenderedBoard {
                text,
                acknowledge_seq: None,
            })
        }
    }
}
