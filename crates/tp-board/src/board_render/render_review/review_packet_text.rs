//! Review envelopes summarize proposals and disclose omitted evidence.

use super::super::{cell, claim_line, diff_lines, entry_line, footer, recipient};
use super::ReviewRenderOmitted;
use crate::board_transport_error::Result;
use std::fmt::Write;
use tp_board_domain::board_protocol::BOARD_API;
use tp_board_store::review_packet::{ReviewCommit, ReviewPacket};
use tp_kernel::output_format::OutputFormat;
use tp_runtime::output::OutputBudget;

pub(super) fn review_text(
    packet: &ReviewPacket,
    omitted: &ReviewRenderOmitted,
    budget: &OutputBudget,
    backend: &str,
) -> Result<String> {
    let mut counts = match serde_json::to_value(&packet.omitted)? {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    if let serde_json::Value::Object(extra) = serde_json::to_value(omitted)? {
        counts.extend(extra);
    }
    let next = counts
        .values()
        .any(|n| n.as_u64().is_some_and(|count| count != 0))
        .then(|| {
            format!(
                "board review {}{} -b {}",
                packet.base,
                packet
                    .agent
                    .as_ref()
                    .map_or_else(String::new, |agent| format!(" {agent}")),
                budget.limit.saturating_mul(2).max(32768)
            )
        });
    if budget.format == OutputFormat::Json {
        return review_json(
            packet,
            serde_json::Value::Object(counts),
            next,
            budget,
            backend,
        );
    }
    let mut text = format!(
        "review {}..{} agent={}\n--- SSOT diff ---\n",
        packet.base,
        packet.head,
        packet.agent.as_ref().map_or("all", |agent| agent.as_str())
    );
    diff_lines(&mut text, &packet.ssot_diff);
    text.push_str("--- entries ---\n");
    for entry in &packet.entries {
        entry_line(&mut text, entry);
    }
    text.push_str("--- tasks ---\n");
    for task in &packet.tasks {
        let _ = writeln!(
            text,
            "{}\t{}\t{}{}",
            task.id,
            task.column,
            cell(task.title.as_str()),
            recipient(&task.assignee)
        );
    }
    text.push_str("--- claims during window ---\n");
    for claim in &packet.claims {
        claim_line(&mut text, claim);
    }
    write_review_commits(&mut text, "linked", &packet.linked);
    write_review_commits(&mut text, "unlinked", &packet.unlinked);
    write_review_tail(&mut text, packet, &counts, next.as_deref(), backend);
    Ok(text)
}

fn review_json(
    packet: &ReviewPacket,
    counts: serde_json::Value,
    next: Option<String>,
    budget: &OutputBudget,
    backend: &str,
) -> Result<String> {
    let mut data = serde_json::to_value(packet)?;
    data["omitted"] = counts;
    data["next"] = serde_json::to_value(next)?;
    let proposals = packet
        .open_proposals
        .iter()
        .map(|proposal| {
            let mut summary = serde_json::to_value(proposal)?;
            if let Some(object) = summary.as_object_mut() {
                object.remove("body");
            }
            summary["stale_base"] = serde_json::json!(proposal.stale_base);
            summary["body_lines"] = serde_json::json!(proposal.body.as_str().lines().count());
            summary["drill"] = serde_json::json!(format!("board show {} -b 32768", proposal.entry));
            Ok(summary)
        })
        .collect::<Result<Vec<_>>>()?;
    data["open_proposals"] = serde_json::Value::Array(proposals);
    budget
        .encode(&serde_json::json!({
            "api": BOARD_API, "backend": backend, "result": {"result": "review", "data": data},
            "commit_trailer": format!("Plan: {}", packet.plan.id),
        }))
        .map_err(Into::into)
}

fn write_review_commits(text: &mut String, title: &str, commits: &[ReviewCommit]) {
    let _ = writeln!(text, "--- {title} commits ---");
    for commit in commits {
        let _ = writeln!(
            text,
            "{}\t{}\tfiles={} +{} -{}",
            commit.commit.oid,
            cell(&commit.commit.subject),
            commit.commit.files,
            commit.commit.insertions,
            commit.commit.deletions
        );
        let _ = writeln!(text, "  author: {}", cell(&commit.commit.author));
        if commit.commit.coauthors.is_empty() {
            text.push_str("  attribution: human\n");
        } else {
            for coauthor in &commit.commit.coauthors {
                let _ = writeln!(
                    text,
                    "  coauthor: {} ({}) <{}>",
                    cell(coauthor.harness.as_str()),
                    cell(&coauthor.model),
                    cell(&coauthor.email)
                );
            }
        }
        for link in &commit.commit.plans {
            let _ = writeln!(
                text,
                "  Plan: {}{}",
                link.plan_id,
                link.task_ordinal
                    .map_or_else(String::new, |ordinal| format!(
                        " Plan-Task: {}.{ordinal}",
                        link.plan_id
                    ))
            );
        }
        for link in &commit.manual_links {
            let seq = link
                .seq
                .map_or_else(|| "unknown".to_owned(), |seq| seq.to_string());
            if let Some(linker) = &link.actor {
                let _ = writeln!(
                    text,
                    "  task {} linked by hand by {} (entry {}, seq {})",
                    link.task,
                    cell(&linker.identity()),
                    link.entry,
                    seq
                );
            } else {
                let _ = writeln!(
                    text,
                    "  task {} linked by hand; historical attribution unknown (entry {}, seq {})",
                    link.task, link.entry, seq
                );
            }
        }
        if let Some(drill) = &commit.drill {
            let _ = writeln!(text, "drill: {}", cell(drill));
        }
    }
}

fn write_review_tail(
    text: &mut String,
    packet: &ReviewPacket,
    counts: &serde_json::Map<String, serde_json::Value>,
    next: Option<&str>,
    backend: &str,
) {
    text.push_str("--- crossed commits ---\n");
    for crossed in &packet.crossed {
        let _ = writeln!(
            text,
            "{}\t{} claimed by {}\t{}\t{}",
            crossed.oid,
            crossed.task,
            cell(&crossed.claimant.identity()),
            crossed.claim_entry,
            cell(crossed.scope.as_str())
        );
    }
    text.push_str("--- open proposals ---\n");
    for proposal in &packet.open_proposals {
        let _ = writeln!(
            text,
            "{} base=@{} ({} lines; board show {} -b 32768){}",
            proposal.entry,
            proposal.base_revision,
            proposal.body.as_str().lines().count(),
            proposal.entry,
            if proposal.stale_base {
                " stale base; rebase before acceptance"
            } else {
                ""
            }
        );
    }
    text.push_str("--- open questions ---\n");
    for entry in &packet.open_questions {
        entry_line(text, entry);
    }
    text.push_str("--- open feedback ---\n");
    for feedback in &packet.open_feedback {
        entry_line(text, &feedback.entry);
    }
    for error in &packet.scan_errors {
        let _ = writeln!(text, "scan incomplete: {}", cell(error));
    }
    text.push_str("omitted:");
    for (field, count) in counts {
        let _ = write!(text, " {field}={count}");
    }
    text.push('\n');
    if let Some(next) = next {
        let _ = writeln!(text, "next: {next}");
    }
    footer(text, backend, Some(packet.plan.id));
}
