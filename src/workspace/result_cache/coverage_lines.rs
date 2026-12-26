//! Workspace coverage in both page formats: the JSON whitelist and the
//! one-line member summary. The summary keeps every member's partial, truncated,
//! fallback and failure state visible; only detail reasons are folded away.

use super::OwnedEntry;
use serde_json::Value;
use std::collections::HashSet;
use tp_index::results::{
    ResultEntry,
    result_lines::{index_progress_summary, lane_summary, unconfigured},
};
use tp_kernel::short_text::lane_reason;

/// Ranks retrieval-lane statuses so the summary can report the worst member.
fn status_rank(status: &str) -> u8 {
    match status {
        "ready" => 0,
        "pending" | "skipped" => 1,
        "partial" => 2,
        _ => 3,
    }
}

/// `MEMBER complete|partial (N unsearched: KIND)[ truncated]; ...; semantic
/// STATUS (REASON); rerank STATUS (REASON)`. A worktree answered by its parent reads
/// `MEMBER@WT warming → served from MEMBER index (N files differ)`; warming and
/// unavailable members add their reason. Never-configured lanes are omitted.
pub(crate) fn member_coverage_summary(values: &[Value]) -> String {
    let mut parts = Vec::with_capacity(values.len() + 2);
    let mut semantic: Option<(&str, Option<&str>)> = None;
    let mut rerank: Option<(&str, Option<&str>)> = None;
    for value in values {
        let member = value["member"].as_str().unwrap_or("?");
        let name = match value["worktree"].as_str() {
            Some(label) => format!("{member}@{label}"),
            None => member.to_owned(),
        };
        let state = value["state"].as_str().unwrap_or("unknown");
        let mut part = match state {
            "searched" if !value["partial"].as_bool().unwrap_or(false) => {
                format!("{name} complete")
            }
            "searched" => format!("{name} {}", partial_text(value)),
            "parent_fallback" => {
                let mut part = format!(
                    "{name} {} → served from {} ({})",
                    value["home_state"].as_str().unwrap_or("warming"),
                    value["served_from"].as_str().unwrap_or("parent index"),
                    differs_text(&value["differs"])
                );
                if value["partial"].as_bool().unwrap_or(false) {
                    part.push(' ');
                    part.push_str(&partial_text(value));
                }
                part
            }
            "timed_out" => format!("{name} timed out"),
            _ => {
                let state = state.replace('_', " ");
                match value["reason"].as_str() {
                    Some(reason) => format!("{name} {state} ({reason})"),
                    None => format!("{name} {state}"),
                }
            }
        };
        if let Some(progress) = value.get("index_progress").and_then(index_progress_summary) {
            part.push_str("; ");
            part.push_str(&progress);
        }
        if value["truncated"].as_bool().unwrap_or(false) {
            part.push_str(" truncated");
        }
        if let Some(refs) = tp_index::search::reference_summary(value) {
            part.push_str(&format!(" ({refs})"));
        }
        if let Some(omitted) = tp_index::results::omitted_hits_summary(value) {
            part.push_str(&format!(" ({omitted})"));
        }
        parts.push(part);
        let issues = &value["issues"];
        if let Some(status) = issues["semantic_status"].as_str()
            && !unconfigured(issues["semantic_reason"].as_str())
            && semantic.is_none_or(|(current, _)| status_rank(status) > status_rank(current))
        {
            semantic = Some((status, issues["semantic_reason"].as_str()));
        }
        let rerank_reason = issues["rerank_reason"].as_str();
        if let Some(status) = issues["rerank_status"].as_str()
            && status != "ready"
            && rerank.is_none_or(|(current, _)| status_rank(status) > status_rank(current))
            && !unconfigured(rerank_reason)
        {
            rerank = Some((status, rerank_reason));
        }
    }
    if let Some((status, reason)) = semantic
        && status != "ready"
    {
        parts.push(lane_summary("semantic", status, reason));
    }
    if let Some((status, reason)) = rerank {
        parts.push(lane_summary("rerank", status, reason));
    }
    parts.join("; ")
}

/// `partial (N unsearched: KIND[, KIND])`, naming why files went unsearched; JSON
/// coverage samples the paths.
fn partial_text(value: &Value) -> String {
    let kinds: Vec<&str> = value["unsearched_kinds"]
        .as_array()
        .map(|kinds| kinds.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut detail = Vec::with_capacity(2);
    match value["unsearched"].as_u64() {
        Some(count) if count > 0 && !kinds.is_empty() => {
            detail.push(format!("{count} unsearched: {}", kinds.join(", ")));
        }
        Some(count) if count > 0 => detail.push(format!("{count} unsearched")),
        _ => {}
    }
    if value["issues"]["live_scan"]["listed_every_file"] == false {
        detail.push("count is a lower bound".to_owned());
    }
    if value["issues"]["worktree_reextraction"]["unsearched_paths_exact"] == false {
        detail.push("worktree_reextraction count unknown".to_owned());
    }
    if detail.is_empty() {
        "partial".to_owned()
    } else {
        format!("partial ({})", detail.join("; "))
    }
}

/// `N files differ`, `no files differ`, or `differences unknown` (null count).
fn differs_text(differs: &Value) -> String {
    match differs.as_u64() {
        None => "differences unknown".to_owned(),
        Some(0) => "no files differ".to_owned(),
        Some(1) => "1 file differs".to_owned(),
        Some(count) => format!("{count} files differ"),
    }
}

/// Appends `<TAB>differs` to the line of each hit whose file may differ in the
/// worktree from the parent index that answered.
pub(crate) fn mark_worktree_differs(text: String, hits: &[OwnedEntry]) -> String {
    let differing: HashSet<&str> = hits
        .iter()
        .filter(|owned| owned.worktree_differs)
        .filter_map(|owned| match &owned.entry {
            ResultEntry::LiveSource(hit) => Some(hit.handle.as_ref()),
            _ => None,
        })
        .collect();
    if differing.is_empty() {
        return text;
    }
    let mut marked = String::with_capacity(text.len() + differing.len() * 8);
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        marked.push_str(body);
        if body
            .split_once('\t')
            .is_some_and(|(handle, _)| differing.contains(handle))
            && !body.ends_with("\tdiffers")
        {
            marked.push_str("\tdiffers");
        }
        if body.len() < line.len() {
            marked.push('\n');
        }
    }
    marked
}

/// Whitelists the coverage keys a JSON page carries. Members share one worker, so
/// a lane reason they have in common is spelled out by the first of them only.
pub(crate) fn compact_coverage(values: &[Value]) -> Vec<Value> {
    let mut told = HashSet::new();
    values
        .iter()
        .map(|value| {
            let Some(object) = value.as_object() else {
                return value.clone();
            };
            let mut compact = serde_json::Map::new();
            for key in [
                "member",
                "root",
                "worktree",
                "state",
                "home_state",
                "served_from",
                "differs",
                "differing_hits",
                "status",
                "available",
                "availability",
                "pending",
                "pending_reason",
                "pending_status",
                "reason",
                "reasons",
                "unavailable_reason",
                "error",
                "failure",
                "generation",
                "retained",
                "truncated",
                "partial",
                "unsearched",
                "unsearched_kinds",
                "index_progress",
                "issues",
            ]
            .into_iter()
            .chain(tp_index::search::REFERENCE_COVERAGE_KEYS)
            .chain([tp_index::results::OMITTED_HITS_KEY])
            {
                if let Some(value) = object.get(key) {
                    compact.insert(key.into(), value.clone());
                }
            }
            if let Some(issues) = compact.get_mut("issues").and_then(Value::as_object_mut) {
                if issues.get("semantic_status").and_then(Value::as_str) == Some("ready") {
                    for key in [
                        "semantic_scope",
                        "semantic_regions",
                        "semantic_total_regions",
                    ] {
                        issues.remove(key);
                    }
                }
                for key in [
                    "semantic_reason",
                    "semantic_preparation_error",
                    "rerank_reason",
                ] {
                    let Some(reason) = object["issues"][key].as_str() else {
                        continue;
                    };
                    if told.insert((key, reason)) {
                        issues.insert(key.into(), lane_reason(reason).into());
                    } else {
                        issues.remove(key);
                    }
                }
            }
            Value::Object(compact)
        })
        .collect()
}

#[cfg(test)]
mod tests;
