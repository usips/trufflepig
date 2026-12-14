//! Line-format board results use shared escaped cells and record renderers.

mod collection_lines;
mod diff_lines;
mod line_cells;
mod record_lines;
mod task_lines;

pub(super) use diff_lines::diff_lines;
pub(super) use line_cells::{cell, footer, recipient};
pub(super) use record_lines::{claim_line, entry_line};

use line_cells::{author, source_suffix, vendor_suffix};
use record_lines::{plan_lines, revision_lines};
use std::fmt::Write;
use task_lines::{pending_lines as render_pending_lines, task_lines as render_task_lines};
use tp_board_domain::board_protocol::{
    BoardReceiptState, BoardResult, ByeOutcome, ByeReply, FeedbackVia, InboxWait,
};

#[expect(
    clippy::too_many_lines,
    reason = "exhaustive BoardResult line formatting match"
)]
pub(super) fn lines_result(result: &BoardResult) -> String {
    let mut text = String::new();
    match result {
        BoardResult::Inbox(inbox) => {
            let first = inbox.events.first().map_or(inbox.cursor, |event| event.seq);
            let last = inbox.events.last().map_or(inbox.cursor, |event| event.seq);
            let plans = inbox
                .events
                .iter()
                .filter_map(|event| event.plan)
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            let _ = writeln!(
                text,
                "inbox {} {first}..{last} ({} events, {plans} plans) wait={}",
                cell(&inbox.actor.identity()),
                inbox.events.len(),
                match inbox.wait {
                    InboxWait::None => "none",
                    InboxWait::Ready => "ready",
                    InboxWait::Timeout => "timeout",
                    InboxWait::Busy => "busy",
                }
            );
            let _ = writeln!(text, "scanned through: {}", inbox.scanned_through);
            for event in &inbox.events {
                let source = source_suffix(event.origin.as_ref(), event.authority.as_ref());
                let vendor = vendor_suffix(event.vendor);
                let _ = writeln!(
                    text,
                    "{}\t{}\t{}\t{}\t{}\t{}{}{}{}{}",
                    event.seq,
                    event
                        .plan
                        .map_or_else(|| "-".to_owned(), |plan| plan.to_string()),
                    event.subject,
                    event.kind,
                    author(
                        &event.actor,
                        event.model.as_deref(),
                        event.effort.as_deref()
                    ),
                    cell(event.summary.as_str()),
                    recipient(&event.to),
                    match event.via {
                        Some(FeedbackVia::Outbox) => "\tvia=outbox spooled unverified",
                        None => "",
                    },
                    vendor,
                    source
                );
            }
            if !inbox.open.is_empty() {
                text.push_str("--- still open ---\n");
            }
            for entry in &inbox.open {
                entry_line(&mut text, entry);
            }
        }
        BoardResult::Entry(view) => {
            entry_line(&mut text, &view.entry);
            let _ = writeln!(
                text,
                "permissions: decide={} supersede={}",
                view.capabilities.can_decide(),
                view.capabilities.can_supersede()
            );
            if let Some(proposal) = &view.proposal {
                let _ = writeln!(
                    text,
                    "proposal {} base={}@{} state={}",
                    proposal.entry, proposal.plan, proposal.base_revision, proposal.state
                );
                for line in proposal.body.as_str().split_inclusive('\n') {
                    let _ = writeln!(text, "| {}", cell(line.trim_end_matches('\n')));
                }
            }
            for entry in &view.replies {
                entry_line(&mut text, entry);
            }
            for entry in &view.backrefs {
                entry_line(&mut text, entry);
            }
            let _ = writeln!(
                text,
                "omitted: replies={} backrefs={}",
                view.replies_omitted, view.backrefs_omitted
            );
        }
        BoardResult::Plan(view) => plan_lines(&mut text, view),
        BoardResult::Revision(revision) => revision_lines(&mut text, revision),
        BoardResult::Search(result) => {
            let _ = writeln!(text, "search truncated={}", result.truncated);
            for hit in &result.hits {
                let _ = writeln!(
                    text,
                    "{}\t{:?}\t{}",
                    hit.target,
                    hit.source,
                    cell(&hit.snippet)
                );
            }
        }
        BoardResult::Session(session) => {
            let _ = writeln!(
                text,
                "hello {} model={} effort={} cursor={}",
                cell(&session.actor.identity()),
                cell(session.model.as_deref().unwrap_or("unclaimed")),
                cell(session.effort.as_deref().unwrap_or("unclaimed")),
                session.cursor
            );
        }
        BoardResult::Cursor(seq) => {
            let _ = writeln!(text, "cursor {seq}");
        }
        BoardResult::Bye(bye) => {
            let _ = writeln!(text, "{}", bye_line(bye));
        }
        BoardResult::Change(change) => {
            let _ = writeln!(
                text,
                "{} seq={} plan={} revision={} task={} deduplicated={}",
                change.entry,
                change.seq,
                change.plan.map_or_else(|| "-".into(), |v| v.to_string()),
                change
                    .revision
                    .map_or_else(|| "-".into(), |v| v.to_string()),
                change.task.map_or_else(|| "-".into(), |v| v.to_string()),
                change.deduplicated
            );
        }
        BoardResult::Receipt(receipt) => match (receipt.state, &receipt.change) {
            (BoardReceiptState::Committed, Some(change)) => {
                let _ = writeln!(
                    text,
                    "receipt key={} committed entry={} seq={} plan={} revision={} task={}",
                    receipt.key,
                    change.entry,
                    change.seq,
                    change
                        .plan
                        .map_or_else(|| "-".into(), |value| value.to_string()),
                    change
                        .revision
                        .map_or_else(|| "-".into(), |value| value.to_string()),
                    change
                        .task
                        .map_or_else(|| "-".into(), |value| value.to_string())
                );
            }
            (BoardReceiptState::Unknown, None) => {
                let _ = writeln!(
                    text,
                    "receipt key={} unknown; no BoardChange receipt is available; this does not establish whether the write failed or is still pending",
                    receipt.key
                );
            }
            _ => text.push_str("invalid Board receipt response\n"),
        },
        BoardResult::Feedback(feedback) => {
            text.push_str("feedback\n");
            for report in &feedback.feedback {
                let _ = writeln!(
                    text,
                    "{}\t{}\t{}",
                    report.entry.id, report.kind, report.state
                );
                entry_line(&mut text, &report.entry);
            }
        }
        BoardResult::TaskView(view) => render_task_lines(&mut text, view),
        BoardResult::Pending(pending) => render_pending_lines(&mut text, pending),
        BoardResult::Overview(_)
        | BoardResult::Attention(_)
        | BoardResult::Feed(_)
        | BoardResult::History(_)
        | BoardResult::Entries(_)
        | BoardResult::Tasks(_)
        | BoardResult::DoneTasks(_)
        | BoardResult::Claims(_) => collection_lines::lines(&mut text, result),
        BoardResult::Repositories(repositories) => {
            for repository in repositories {
                let _ = writeln!(
                    text,
                    "repo {}\t{}\t{}",
                    repository.registration.repo_key,
                    cell(&repository.registration.common_dir.to_string_lossy()),
                    cell(repository.scan_error.as_deref().unwrap_or("ready"))
                );
            }
        }
        BoardResult::Projects(projects) => {
            for project in projects {
                let _ = writeln!(
                    text,
                    "project {}\t{}\tplans={}\tunavailable={}",
                    cell(&project.id),
                    cell(&project.name),
                    project.plan_count,
                    project.unavailable.len()
                );
                for member in &project.unavailable {
                    let _ = writeln!(
                        text,
                        "unavailable {}\t{}",
                        cell(&member.name),
                        cell(&member.root)
                    );
                }
            }
        }
        BoardResult::Registered(repository) => {
            let _ = writeln!(
                text,
                "registered {}\t{}",
                repository.repo_key,
                cell(&repository.common_dir.to_string_lossy())
            );
        }
        BoardResult::CommitsLinked(result) => {
            let _ = writeln!(text, "ingest inserted={}", result.inserted);
            for plan in &result.unknown_plans {
                let _ = writeln!(text, "unknown plan: {plan}");
            }
            for task in &result.unknown_tasks {
                let _ = writeln!(text, "unknown task: {task}; commit linked to its plan");
            }
        }
        BoardResult::Queued { import_key } => {
            let _ = writeln!(
                text,
                "queued: pending import ({})",
                cell(&import_key.to_string())
            );
        }
        BoardResult::ScanRecorded => text.push_str("scan recorded\n"),
        BoardResult::RepoPathForgotten => text.push_str("repository path removed\n"),
        BoardResult::Diff(_) | BoardResult::Review(_) => {
            unreachable!("diffs and reviews have dedicated renderers")
        }
    }
    text
}

/// One line that tells a fresh bye from a repeated or empty one; a repeat
/// labels the original bye's cursor and reports that nothing was written.
pub(super) fn bye_line(bye: &ByeReply) -> String {
    match (bye.outcome, bye.entry, bye.seq) {
        (ByeOutcome::Ended, Some(entry), Some(seq)) => {
            format!("bye ended session {entry} cursor {seq}")
        }
        (ByeOutcome::Ended, ..) => "bye ended session".into(),
        (ByeOutcome::AlreadyEnded, Some(entry), Some(seq)) => {
            format!("bye already ended; original bye {entry} cursor {seq}; no new event")
        }
        (ByeOutcome::AlreadyEnded, ..) => "bye already ended; no new event".into(),
        (ByeOutcome::NoSession, ..) => "bye no session; nothing to end".into(),
    }
}
