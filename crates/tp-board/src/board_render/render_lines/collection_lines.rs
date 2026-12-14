//! Bounded collection pages retain their sequence boundaries in line output.
use super::{author, cell, claim_line, entry_line, source_suffix, vendor_suffix};
use std::fmt::Write;
use tp_board_domain::board_protocol::{BoardResult, FeedbackVia};

#[expect(
    clippy::too_many_lines,
    reason = "exhaustive collection BoardResult line formatting match"
)]
pub(super) fn lines(text: &mut String, result: &BoardResult) {
    match result {
        BoardResult::Overview(page) => {
            let _ = writeln!(
                text,
                "overview through={} omitted={}",
                page.through, page.omitted
            );
            for item in &page.plans {
                let _ = writeln!(
                    text,
                    "{}\t{}\tquestions={} proposals={} feedback={} tasks_omitted={} claims_omitted={}",
                    item.plan.id,
                    cell(item.plan.title.as_str()),
                    item.open_questions,
                    item.open_proposals,
                    item.open_feedback,
                    item.tasks_omitted,
                    item.claims_omitted
                );
            }
        }
        BoardResult::Attention(page) => {
            let _ = writeln!(
                text,
                "attention {} through={} entries_omitted={} claims_omitted={}",
                cell(&page.actor.identity()),
                page.through,
                page.entries_omitted,
                page.claims_omitted
            );
            for entry in &page.entries {
                entry_line(text, entry);
                if page.rebase_needed.contains(&entry.id) {
                    let _ = writeln!(text, "rebase needed: {}", entry.id);
                }
            }
            for item in &page.stale_claims {
                claim_line(text, &item.claim);
            }
        }
        BoardResult::Feed(page) => {
            let _ = writeln!(text, "feed after={} through={}", page.after, page.through);
            for event in &page.events {
                let source = source_suffix(event.origin.as_ref(), event.authority.as_ref());
                let vendor = vendor_suffix(event.vendor);
                let _ = writeln!(
                    text,
                    "{}\t{}\t{}\t{}\t{}{}{}{}",
                    event.seq,
                    event.subject,
                    event.kind,
                    author(
                        &event.actor,
                        event.model.as_deref(),
                        event.effort.as_deref()
                    ),
                    cell(event.summary.as_str()),
                    match event.via {
                        Some(FeedbackVia::Outbox) => "\tvia=outbox spooled unverified",
                        None => "",
                    },
                    vendor,
                    source
                );
            }
        }
        BoardResult::History(page) => {
            let _ = writeln!(
                text,
                "history {} after={} through={}",
                page.plan, page.after, page.through
            );
            for revision in &page.revisions {
                let _ = writeln!(
                    text,
                    "{}\t{:?}\t{}\t{}\t{}",
                    revision.id,
                    revision.source,
                    cell(&revision.actor.identity()),
                    revision.seq,
                    cell(revision.summary.as_str())
                );
            }
        }
        BoardResult::Entries(page) => {
            let _ = writeln!(text, "entries through={}", page.through);
            for entry in &page.entries {
                entry_line(text, entry);
            }
        }
        BoardResult::Tasks(page) => {
            let _ = writeln!(
                text,
                "tasks {} through={} omitted={}",
                page.plan, page.through, page.omitted
            );
            for task in &page.tasks {
                let _ = writeln!(
                    text,
                    "{}\t{}\t{}",
                    task.id,
                    task.column,
                    cell(task.title.as_str())
                );
            }
        }
        BoardResult::DoneTasks(page) => {
            let _ = writeln!(text, "done omitted={}", page.omitted);
            for task in &page.tasks {
                let _ = writeln!(
                    text,
                    "{}\t{}\tcompleted={}",
                    task.id,
                    cell(task.title.as_str()),
                    task.done_at
                        .map_or_else(|| "unknown".into(), |time| time.to_string())
                );
            }
        }
        BoardResult::Claims(page) => {
            let _ = writeln!(
                text,
                "claims through={} omitted={}",
                page.through, page.omitted
            );
            for item in &page.claims {
                claim_line(text, &item.claim);
            }
        }
        _ => unreachable!("collection lines require a collection"),
    }
}
