//! Shorter cache-free coverage for pages whose full coverage does not fit the
//! budget: `Compact` keeps every field the coverage summary and follow-up read,
//! `Minimal` keeps completeness, absence, scan limits and requested model states.
use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CoverageDetail {
    Full,
    Compact,
    Minimal,
}

const COMPACT_KEYS: [&str; 23] = [
    "complete",
    "absence",
    "indexed_files",
    "total_files",
    "excluded_files",
    "parse_failures",
    "walk_failures",
    "current_source_unsearched",
    "unsearched_paths",
    "live_read_failures",
    "live_walk_failures",
    "live_unscanned_files",
    "live_scan",
    "semantic_status",
    "rerank_status",
    "semantic_reason",
    "rerank_reason",
    "filter_diagnosis",
    "reference_sites",
    "reference_files",
    "omitted_hits",
    "hint",
    "next_step",
];
const MINIMAL_KEYS: [&str; 7] = [
    "complete",
    "absence",
    "current_source_unsearched",
    "semantic_status",
    "rerank_status",
    "indexed_files",
    "total_files",
];
const CURRENT_SOURCE_KEYS: [&str; 6] = [
    "complete",
    "limit",
    "body_lane",
    "unsearched_unknown",
    "unsearched_lower_bound",
    "prefiltered_files",
];

/// `coverage` (one repository's object or workspace member rows) at `detail`.
pub(super) fn digest(coverage: &Value, detail: CoverageDetail) -> Value {
    match (coverage, detail) {
        (_, CoverageDetail::Full) => coverage.clone(),
        (Value::Array(rows), _) => {
            Value::Array(rows.iter().map(|row| member_row(row, detail)).collect())
        }
        (Value::Object(_), detail) => {
            let keys: &[&str] = if detail == CoverageDetail::Compact {
                &COMPACT_KEYS
            } else {
                &MINIMAL_KEYS
            };
            let mut object = pick(coverage, keys);
            let current = pick(&coverage["current_source"], &CURRENT_SOURCE_KEYS);
            if !current.is_empty() {
                object.insert("current_source".into(), Value::Object(current));
            }
            Value::Object(object)
        }
        _ => coverage.clone(),
    }
}

/// One workspace member row with its nested coverage folded into a few fields.
fn member_row(row: &Value, detail: CoverageDetail) -> Value {
    let mut object = pick(row, &["member", "state", "hits", "worktree", "truncated"]);
    let coverage = &row["coverage"];
    let mut copy = |key: &str, value: &Value| {
        if !value.is_null() {
            object.insert(key.into(), value.clone());
        }
    };
    copy("complete", &coverage["complete"]);
    copy("absence", &coverage["absence"]);
    copy("unsearched", &coverage["current_source_unsearched"]);
    copy("limit", &coverage["current_source"]["limit"]);
    for key in ["unsearched_unknown", "unsearched_lower_bound"] {
        let flag = &coverage["current_source"][key];
        if detail == CoverageDetail::Compact || flag == true {
            copy(key, flag);
        }
    }
    for key in ["semantic_status", "rerank_status"] {
        copy(key, &coverage[key]);
    }
    copy("reason", &row["reason"]);
    if detail == CoverageDetail::Compact {
        copy("unsearched_paths", &coverage["unsearched_paths"]);
    }
    Value::Object(object)
}

fn pick(value: &Value, keys: &[&str]) -> Map<String, Value> {
    let mut picked = Map::new();
    for key in keys {
        if let Some(found) = value.get(*key) {
            picked.insert((*key).into(), found.clone());
        }
    }
    picked
}

/// The first coverage object with advice, or null when no member has advice.
pub(super) fn follow_up(coverage: &Value) -> &Value {
    match coverage {
        Value::Array(rows) => rows
            .iter()
            .map(|row| &row["coverage"])
            .find(|coverage| coverage.get("hint").is_some())
            .unwrap_or(&Value::Null),
        value => value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn interrupted_listing_keeps_one_lower_bound_in_compact_coverage() {
        let coverage = json!({
            "complete":false, "absence":"not_proven", "live_unscanned_files":7,
            "live_scan":{"status":"incomplete", "reason":"deadline", "listed_every_file":false},
            "current_source_unsearched":7,
            "current_source":{"limit":"deadline", "unsearched_lower_bound":true}
        });
        let compact = digest(&coverage, CoverageDetail::Compact);
        assert_eq!(compact["live_scan"]["listed_every_file"], false);
        let lines = crate::results::result_lines::single_repo_coverage(&compact);
        assert!(
            lines.contains("partial (7+ unsearched: deadline)"),
            "{lines}"
        );
        assert!(!lines.contains("unread_at_deadline"), "{lines}");
        assert!(lines.contains("absence=not_proven"), "{lines}");
    }

    #[test]
    fn minimal_coverage_preserves_limits_and_requested_lane_failures() {
        let coverage = json!({
            "complete": false,
            "absence": "not_proven",
            "current_source_unsearched": 4,
            "current_source": {"limit":"deadline", "unsearched_lower_bound":true},
            "semantic_status": "unavailable",
            "rerank_status": "unavailable"
        });
        let single = digest(&coverage, CoverageDetail::Minimal);
        let lines = crate::results::result_lines::single_repo_coverage(&single);
        for detail in [
            "4+ unsearched: deadline",
            "semantic unavailable",
            "rerank unavailable",
            "absence=not_proven",
        ] {
            assert!(lines.contains(detail), "{lines}");
        }
        let member = json!({"member":"engine", "state":"searched", "coverage":coverage});
        let row = member_row(&member, CoverageDetail::Minimal);
        let lines = super::super::workspace_stateless_coverage(&[row]);
        for detail in [
            "engine partial",
            "4+ unsearched: deadline",
            "semantic unavailable",
            "rerank unavailable",
        ] {
            assert!(lines.contains(detail), "{lines}");
        }
    }
}
