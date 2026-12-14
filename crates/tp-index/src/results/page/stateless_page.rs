mod coverage_digest;

use super::{SNIPPET_PAGE_FLOOR, largest_fitting};
use crate::index_error::Result;
use crate::results::{Hit, HitDetail, ResultEntry, ResultSet, compact_hit};
use coverage_digest::CoverageDetail;
use serde_json::{Value, json};
use std::path::Path;
use tp_kernel::output_format::{
    OutputFormat,
    lines_format::{HINT_KEY, NextCommand},
};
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
        let members = object.entry("members").or_insert_with(|| json!({}));
        if let Some(members) = members.as_object_mut() {
            for (root, member, _) in &ranked {
                if let Some(member) = member {
                    members.insert(
                        (*member).to_owned(),
                        tp_kernel::path_codec::encode_path(root).into(),
                    );
                }
            }
        }
        object.insert("coverage".into(), coverage);
        object.insert("truncated".into(), truncated.into());
    }
    render_ephemeral(&hits, Value::Null, &envelope, truncated, hits.len(), budget)
}

/// Renders the page with the most hits that fits, trying full coverage first,
/// then shorter digests; a digest keeps the hint and follow-up command.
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
    let follow_up = coverage_digest::follow_up(&coverage);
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
            follow_up: &follow_up,
            source_truncated,
            max_count,
            budget,
        };
        if let Some((count, rendered)) = page.largest_fitting()? {
            if count == max_count {
                return Ok(rendered);
            }
            if best.as_ref().is_none_or(|(shown, _)| count > *shown) {
                best = Some((count, rendered));
            }
        }
    }
    best.map(|(_, rendered)| rendered).ok_or_else(|| {
        coded!(
            BudgetTooSmall,
            "no stateless result page envelope fits; increase --budget"
        )
        .into()
    })
}

/// One rendering attempt at a fixed coverage detail.
struct PageParts<'a> {
    hits: &'a [(&'a Hit, &'a Path, Option<&'a str>)],
    coverage: Value,
    metadata: &'a Value,
    follow_up: &'a (Option<String>, Option<String>),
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
            follow_up,
            source_truncated,
            max_count,
            budget,
        } = self;
        let (hits, source_truncated, max_count, budget) =
            (*hits, *source_truncated, *max_count, *budget);
        let metadata_truncated = metadata["truncated"].as_bool().unwrap_or(false);
        let any_omitted =
            |count: usize| source_truncated || metadata_truncated || count < hits.len();
        let (hint, next_step) = follow_up;
        let next = next_step.as_deref().and_then(|step| {
            let (verb, rest) = step.split_once(' ')?;
            Some(NextCommand {
                verb,
                cursor: rest,
                hint: hint.as_deref(),
            })
        });
        let render = |count: usize, detail: HitDetail| -> Result<String> {
            match budget.format {
                OutputFormat::Json => {
                    let mut value = metadata.as_object().cloned().unwrap_or_default();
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
                    if next.is_none()
                        && let Some(hint) = hint
                    {
                        // A hint without a follow-up command still ends the coverage line.
                        coverage_line.push('\n');
                        coverage_line.push_str(HINT_KEY);
                        coverage_line.push_str(hint);
                    }
                    Ok(crate::results::result_lines::page_text(
                        rendered_entries,
                        detail,
                        &coverage_line,
                        next.as_ref(),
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
                        detail.push(format!("{unsearched} unsearched: {reason}"));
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
                    if let Some(paths) = crate::results::result_lines::format_unsearched_paths(row)
                    {
                        detail.push(format!("paths: {paths}"));
                    }
                    if detail.is_empty() {
                        format!("{name} partial")
                    } else {
                        format!("{name} partial ({})", detail.join("; "))
                    }
                }
            }
            _ => match row["reason"].as_str() {
                Some(reason) => format!("{name} {state} ({})", ellipsize(reason, 120)),
                None => format!("{name} {state}"),
            },
        };
        if row["truncated"].as_bool().unwrap_or(false) {
            part.push_str(" truncated");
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

fn ellipsize(text: &str, max_chars: usize) -> String {
    let mut short: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        short.push('…');
    }
    short
}
