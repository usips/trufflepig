mod coverage_digest;

use super::{SNIPPET_PAGE_FLOOR, largest_fitting};
use crate::index_error::Result;
use crate::results::{Hit, HitDetail, ResultEntry, ResultSet, compact_hit};
use coverage_digest::CoverageDetail;
use serde_json::{Value, json};
use std::path::Path;
use tp_kernel::output_format::{
    OutputFormat,
    lines_format::{HINT_KEY, NEXT_KEY, TRUNCATED_LINE},
};
use tp_kernel::short_text::{REASON_CHARS, ellipsize};
use tp_runtime::output::OutputBudget;

/// Renders a current-source result without creating a persisted result set.
pub(crate) fn stateless_page(
    root: &Path,
    member: Option<&str>,
    set: &ResultSet,
    metadata: &Value,
    limit: usize,
    budget: &OutputBudget,
) -> Result<String> {
    let hits = set
        .hits
        .iter()
        .map(|hit| (hit, root, member))
        .collect::<Vec<_>>();
    render_ephemeral(
        &hits,
        set.coverage.clone(),
        metadata,
        set.truncated,
        limit,
        budget,
    )
}

/// Fairly merges member-local ranks and renders one cache-free page.
pub(crate) fn stateless_page_members(
    parts: &[(&Path, Option<&str>, &ResultSet)],
    metadata: &Value,
    limit: usize,
    budget: &OutputBudget,
) -> Result<String> {
    let mut ranked = Vec::with_capacity(parts.len());
    let mut source_truncated = false;
    for (root, member, set) in parts {
        source_truncated |= set.truncated;
        ranked.push((*root, *member, set.hits.as_slice()));
    }

    let total_hits = ranked
        .iter()
        .map(|(_, _, hits)| hits.len())
        .fold(0usize, usize::saturating_add);
    let mut hits = Vec::with_capacity(total_hits.min(limit).min(budget.limit));
    let mut rank = 0;
    while hits.len() < limit && hits.len() < budget.limit {
        let mut added = false;
        for (root, member, member_hits) in &ranked {
            if let Some(hit) = member_hits.get(rank) {
                hits.push((hit, *root, *member));
                added = true;
                if hits.len() >= limit || hits.len() >= budget.limit {
                    break;
                }
            }
        }
        if !added {
            break;
        }
        rank += 1;
    }

    let coverage = metadata
        .get("coverage")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let metadata_truncated = metadata["truncated"].as_bool().unwrap_or(false);
    let truncated = source_truncated
        || metadata_truncated
        || total_hits > hits.len()
        || parts
            .iter()
            .any(|(_, _, set)| set.coverage["absence"] == "not_proven");

    let mut envelope = metadata.clone();
    if !envelope.is_object() {
        envelope = json!({"metadata": envelope});
    }
    if let Some(object) = envelope.as_object_mut() {
        object.insert("coverage".into(), coverage);
        object.insert("truncated".into(), truncated.into());
        if total_hits == 0 && truncated {
            object.insert("absence".into(), "not_proven".into());
        }
    }
    render_ephemeral(&hits, Value::Null, &envelope, truncated, hits.len(), budget)
}

/// Fit the hits and coverage first. Optional advice uses the remaining space.
fn render_ephemeral(
    hits: &[(&Hit, &Path, Option<&str>)],
    coverage: Value,
    metadata: &Value,
    source_truncated: bool,
    limit: usize,
    budget: &OutputBudget,
) -> Result<String> {
    let max_count = hits.len().min(limit).min(budget.limit);
    let from_metadata = coverage.is_null();
    let coverage = if from_metadata {
        metadata
            .get("coverage")
            .cloned()
            .unwrap_or_else(|| json!({}))
    } else {
        coverage
    };
    let mut best: Option<(usize, String)> = None;
    // A lines page already summarizes coverage in one line, so it starts compact.
    let details: &[CoverageDetail] = match budget.format {
        OutputFormat::Json => &[
            CoverageDetail::Full,
            CoverageDetail::Compact,
            CoverageDetail::Minimal,
        ],
        OutputFormat::Lines => &[CoverageDetail::Compact, CoverageDetail::Minimal],
    };
    for &detail in details {
        let digest = coverage_digest::digest(&coverage, detail);
        let mut digest_metadata = metadata.clone();
        if from_metadata && let Some(object) = digest_metadata.as_object_mut() {
            object.insert("coverage".into(), digest.clone());
        }
        let page = PageParts {
            hits,
            coverage: digest,
            metadata: &digest_metadata,
            source_truncated,
            max_count,
            budget,
        };
        if let Some((count, rendered)) = page.largest_fitting()?
            && best.as_ref().is_none_or(|(shown, _)| count > *shown)
        {
            best = Some((count, rendered));
            if count == max_count {
                break;
            }
        }
    }
    let (_, mut rendered) = best.ok_or_else(|| {
        coded!(
            BudgetTooSmall,
            "no stateless result page envelope fits; increase --budget"
        )
    })?;
    if budget.format == OutputFormat::Lines {
        add_follow_up(&mut rendered, &coverage, budget);
        crate::results::result_lines::append_lanes(&mut rendered, &coverage);
    }
    Ok(rendered)
}

/// Prefer the short explanation. Insert a complete command before it only if
/// both fit, keeping the truncation marker last.
fn add_follow_up(page: &mut String, coverage: &Value, budget: &OutputBudget) {
    let source = coverage_digest::follow_up(coverage);
    let offset = page
        .strip_suffix('\n')
        .and_then(|text| text.strip_suffix(TRUNCATED_LINE))
        .map_or(page.len(), str::len);
    for (key, prefix) in [("hint", HINT_KEY), ("next_step", NEXT_KEY)] {
        if let Some(text) = source[key].as_str() {
            let line = format!("{prefix}{text}\n");
            page.insert_str(offset, &line);
            if !budget.fits(page) {
                page.replace_range(offset..offset + line.len(), "");
                break;
            }
        }
    }
}

/// One rendering attempt at a fixed coverage detail.
struct PageParts<'a> {
    hits: &'a [(&'a Hit, &'a Path, Option<&'a str>)],
    coverage: Value,
    metadata: &'a Value,
    source_truncated: bool,
    max_count: usize,
    budget: &'a OutputBudget,
}

impl PageParts<'_> {
    /// The fitting page with the most hits at this detail, or `None`.
    fn largest_fitting(&self) -> Result<Option<(usize, String)>> {
        let Self {
            hits,
            coverage,
            metadata,
            source_truncated,
            max_count,
            budget,
        } = self;
        let (hits, source_truncated, max_count, budget) =
            (*hits, *source_truncated, *max_count, *budget);
        let metadata_truncated = metadata["truncated"].as_bool().unwrap_or(false);
        let any_omitted =
            |count: usize| source_truncated || metadata_truncated || count < hits.len();
        let render = |count: usize, detail: HitDetail| -> Result<String> {
            match budget.format {
                OutputFormat::Json => {
                    let mut value = metadata.as_object().cloned().unwrap_or_default();
                    // Coverage names every member. Only visible hits need a root
                    // mapping, or long checkout paths can crowd out all hits.
                    if coverage.is_array() {
                        let mut members = serde_json::Map::new();
                        for (_, root, member) in &hits[..count] {
                            if let Some(name) = member
                                && !members.contains_key(*name)
                            {
                                members.insert(
                                    (*name).to_owned(),
                                    tp_kernel::path_codec::encode_path(root).into(),
                                );
                            }
                        }
                        value.insert("members".into(), Value::Object(members));
                    }
                    let rendered_hits = hits[..count]
                        .iter()
                        .map(|(hit, root, member)| compact_hit(hit, root, *member, detail))
                        .collect::<Result<Vec<_>>>()?;
                    value.insert("generation".into(), 0.into());
                    value.insert("coverage".into(), coverage.clone());
                    value.insert("tokenizer".into(), "o200k_base".into());
                    value.insert("hits".into(), Value::Array(rendered_hits));
                    value.insert("next".into(), Value::Null);
                    value.insert("truncated".into(), any_omitted(count).into());
                    Ok(budget.encode(&Value::Object(value))?)
                }
                OutputFormat::Lines => {
                    let entries = hits[..count]
                        .iter()
                        .map(|(hit, _, _)| ResultEntry::LiveSource((**hit).clone()))
                        .collect::<Vec<_>>();
                    let rendered_entries = entries
                        .iter()
                        .zip(hits[..count].iter())
                        .map(|(entry, (_, _, member))| (*member, entry));
                    let mut coverage_line = if let Some(rows) = coverage.as_array() {
                        workspace_stateless_coverage(rows)
                    } else {
                        crate::results::result_lines::single_repo_coverage(coverage)
                    };
                    append_stateless_metadata(&mut coverage_line, metadata);
                    Ok(crate::results::result_lines::page_text(
                        rendered_entries,
                        detail,
                        &coverage_line,
                        None,
                        any_omitted(count),
                    ))
                }
            }
        };

        let snippet_floor = max_count.min(SNIPPET_PAGE_FLOOR);
        if snippet_floor > 0 {
            let full = HitDetail {
                names: true,
                snippets: true,
            };
            let count = largest_fitting(max_count, |count| {
                render(count, full).map(|text| budget.fits(&text))
            })?;
            if count >= snippet_floor {
                return Ok(Some((count, render(count, full)?)));
            }
        }
        for names in [false, true] {
            let detail = HitDetail {
                names,
                snippets: false,
            };
            let count = largest_fitting(max_count, |count| {
                render(count, detail).map(|text| budget.fits(&text))
            })?;
            if count > 0 || budget.fits(&render(0, detail)?) {
                return Ok(Some((count, render(count, detail)?)));
            }
        }
        Ok(None)
    }
}

/// Per-member readable summary for workspace `--no-cache` `lines` pages.
fn workspace_stateless_coverage(rows: &[Value]) -> String {
    let mut parts = Vec::with_capacity(rows.len());
    for row in rows {
        let member = row["member"].as_str().unwrap_or("?");
        let name = match row["worktree"].as_str() {
            Some(label) => format!("{member}@{label}"),
            None => member.to_owned(),
        };
        let state = row["state"].as_str().unwrap_or("unknown");
        let mut part = match state {
            "searched" => {
                let unsearched = row["unsearched"].as_u64().unwrap_or(0);
                let unknown = row["unsearched_unknown"].as_bool().unwrap_or(false);
                let complete = row["complete"].as_bool().unwrap_or_else(|| {
                    unsearched == 0 && !unknown && row["absence"] != "not_proven"
                });
                if complete {
                    format!("{name} complete")
                } else {
                    let mut detail = Vec::with_capacity(3);
                    let limit = row["limit"].as_str();
                    if unsearched > 0 {
                        let reason = limit.unwrap_or("unread");
                        let lower_bound = if row["unsearched_lower_bound"] == true {
                            "+"
                        } else {
                            ""
                        };
                        detail.push(format!("{unsearched}{lower_bound} unsearched: {reason}"));
                        if unknown {
                            detail.push("count unknown".to_owned());
                        }
                    } else if unknown {
                        detail.push(match limit {
                            Some(reason) => format!("unsearched unknown: {reason}"),
                            None => "unsearched unknown".to_owned(),
                        });
                    } else if let Some(reason) = limit {
                        detail.push(reason.to_owned());
                    }
                    if detail.is_empty() {
                        format!("{name} partial")
                    } else {
                        format!("{name} partial ({})", detail.join("; "))
                    }
                }
            }
            _ => match row["reason"].as_str() {
                Some(reason) => format!("{name} {state} ({})", ellipsize(reason, REASON_CHARS)),
                None => format!("{name} {state}"),
            },
        };
        if row["truncated"].as_bool().unwrap_or(false) {
            part.push_str(" truncated");
        }
        for (label, key) in [("semantic", "semantic_status"), ("rerank", "rerank_status")] {
            if let Some(status) = row[key].as_str() {
                part.push_str(&format!(
                    "; {label} {status} (stateless current-source mode)"
                ));
            }
        }
        parts.push(part);
    }
    parts.join("; ")
}

/// Appends workspace scope and auto-fallback annotations to a `lines` coverage summary.
fn append_stateless_metadata(summary: &mut String, metadata: &Value) {
    let mut push = |text: String| {
        if !summary.is_empty() {
            summary.push_str("; ");
        }
        summary.push_str(&text);
    };
    if metadata["absence"] == "not_proven" {
        push("absence=not_proven".to_owned());
    }
    if let Some(scope) = metadata["scope"].as_str() {
        push(format!("scope {scope}"));
    }
    if let Some(fallback) = metadata
        .get("cache_fallback")
        .filter(|value| value.is_object())
    {
        let status = fallback["status"].as_str().unwrap_or("unavailable");
        push(format!("cache_fallback {status}"));
    }
    if let Some(router) = metadata
        .get("router_fallback")
        .filter(|value| value.is_object())
    {
        let cause = router["cause"].as_str().unwrap_or("active");
        push(format!("router_fallback {cause}"));
    }
}
