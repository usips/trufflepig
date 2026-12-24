//! Budgeted result pages over one repository's immutable result set.
//! Fitting binary-searches the hit count against the rendered text, JSON or
//! lines. Snippets stay while `SNIPPET_PAGE_FLOOR` hits fit; then names are
//! dropped first and a lone ambiguous JSON hit trims candidates.

mod page_window;
mod stateless_page;
#[cfg(test)]
mod tests;

use page_window::load_window;

use super::{HitDetail, StoredResultSet, compact_entry_for_page};
use crate::index_error::Result;
use crate::results::result_lines;
use crate::store::Store;
use serde_json::Value;
use std::path::Path;
use tp_kernel::{identity::ResultCursor, output_format::OutputFormat};
use tp_runtime::output::OutputBudget;

/// Pages keep snippets only while at least this many hits (or all available
/// hits) still fit; otherwise more locators beat fewer previews.
pub(crate) const SNIPPET_PAGE_FLOOR: usize = 8;

/// Largest count in `0..=max` for which `fits` holds, assuming monotonicity.
pub fn largest_fitting<E>(
    max: usize,
    mut fits: impl FnMut(usize) -> std::result::Result<bool, E>,
) -> std::result::Result<usize, E> {
    let (mut low, mut high) = (0, max);
    while low < high {
        let count = low + (high - low).div_ceil(2);
        if fits(count)? {
            low = count;
        } else {
            high = count - 1;
        }
    }
    Ok(low)
}

/// Renders the snippet tier when it keeps at least `SNIPPET_PAGE_FLOOR` hits.
pub fn snippet_page<E>(
    max_count: usize,
    budget: &OutputBudget,
    render: impl Fn(usize, HitDetail) -> std::result::Result<String, E>,
) -> std::result::Result<Option<String>, E> {
    let floor = max_count.min(SNIPPET_PAGE_FLOOR);
    if floor == 0 {
        return Ok(None);
    }
    let full = HitDetail {
        names: true,
        snippets: true,
    };
    let count = largest_fitting(max_count, |count| Ok(budget.fits(&render(count, full)?)))?;
    Ok(if count >= floor {
        Some(render(count, full)?)
    } else {
        None
    })
}

pub(crate) use stateless_page::{stateless_page, stateless_page_members};

pub fn page(
    store: &Store,
    id: &str,
    offset: usize,
    limit: usize,
    budget: &OutputBudget,
) -> Result<String> {
    let (set, total) = load_window(store, id, offset, limit.min(budget.limit))?;
    let mut text = fit_page(store, &set, total, id, offset, limit, budget)?;
    if budget.format == OutputFormat::Lines {
        result_lines::append_lanes(&mut text, &set.coverage);
    }
    Ok(text)
}

/// Fits the leading hits of `set`, the window at `offset` of a set of `total`.
fn fit_page(
    store: &Store,
    set: &StoredResultSet,
    total: usize,
    id: &str,
    offset: usize,
    limit: usize,
    budget: &OutputBudget,
) -> Result<String> {
    let available = total - offset;
    let max_count = set.hits.len();
    let compact_live = set.coverage["endpoint"] != "published_working_tree";
    let coverage_line = result_lines::single_repo_coverage(&set.coverage);
    let render_detail =
        |count: usize, detail: HitDetail, candidate_limit: Option<usize>| -> Result<String> {
            match budget.format {
                OutputFormat::Json => Ok(budget.encode(&page_value(
                    set,
                    id,
                    store.root.as_path(),
                    &PageSlice {
                        offset,
                        total,
                        count,
                        detail,
                        candidate_limit,
                        compact_live,
                    },
                )?)?),
                OutputFormat::Lines => {
                    let cursor = result_lines::next_cursor(id, offset, count, total);
                    let next = cursor
                        .as_deref()
                        .map(|cursor| result_lines::more_command(cursor, offset, count, limit));
                    Ok(result_lines::page_text(
                        set.hits[..count].iter().map(|entry| (None, entry)),
                        detail,
                        &coverage_line,
                        next.as_ref(),
                        set.truncated,
                    ))
                }
            }
        };
    if let Some(text) = snippet_page(max_count, budget, |count, detail| {
        render_detail(count, detail, None)
    })? {
        return Ok(text);
    }
    let render = |count: usize, names: bool, candidate_limit: Option<usize>| {
        let detail = HitDetail {
            names,
            snippets: false,
        };
        render_detail(count, detail, candidate_limit)
    };

    for names in [false, true] {
        let low = largest_fitting(max_count, |count| {
            render(count, names, None).map(|text| budget.fits(&text))
        })?;
        if low > 0 {
            let named = render(low, true, None)?;
            if budget.fits(&named) {
                return Ok(named);
            }
            return render(low, names, None);
        }

        // A single ambiguous hit may carry a large candidate list. Trim it by
        // binary search only after the ordinary page shape fails to fit.
        if max_count > 0
            && budget.format == OutputFormat::Json
            && let Some(text) = fit_trimmed_single_hit(
                set,
                id,
                store.root.as_path(),
                &PageSlice {
                    offset,
                    total,
                    count: 1,
                    detail: HitDetail {
                        names,
                        snippets: false,
                    },
                    candidate_limit: None,
                    compact_live,
                },
                budget,
                |candidate_limit| render(1, names, Some(candidate_limit)),
            )?
        {
            return Ok(text);
        }
    }

    if available == 0 {
        let text = render(0, false, None)?;
        if budget.fits(&text) {
            return Ok(text);
        }
    }
    Err(coded!(
        BudgetTooSmall,
        "no hit and pagination envelope fit; increase --budget"
    )
    .into())
}

struct PageSlice {
    offset: usize,
    total: usize,
    count: usize,
    detail: HitDetail,
    candidate_limit: Option<usize>,
    compact_live: bool,
}

fn fit_trimmed_single_hit(
    set: &StoredResultSet,
    id: &str,
    root: &Path,
    slice: &PageSlice,
    budget: &OutputBudget,
    render_with_limit: impl Fn(usize) -> Result<String>,
) -> Result<Option<String>> {
    let value = page_value(set, id, root, slice)?;
    let total = value["hits"][0]["candidates"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    if total == 0 {
        return Ok(None);
    }
    let mut low = 0;
    let mut high = total;
    while low < high {
        let candidate_limit = low + (high - low).div_ceil(2);
        if budget.fits(&render_with_limit(candidate_limit)?) {
            low = candidate_limit;
        } else {
            high = candidate_limit - 1;
        }
    }
    let text = render_with_limit(low)?;
    Ok(budget.fits(&text).then_some(text))
}

fn page_value(set: &StoredResultSet, id: &str, root: &Path, slice: &PageSlice) -> Result<Value> {
    let &PageSlice {
        offset,
        total,
        count,
        detail,
        candidate_limit,
        compact_live,
    } = slice;
    let mut hits = set.hits[..count]
        .iter()
        .map(|entry| compact_entry_for_page(entry, root, None, detail, compact_live))
        .collect::<Result<Vec<_>>>()?;
    if let Some(limit) = candidate_limit {
        for hit in &mut hits {
            let Some(candidates) = hit["candidates"].as_array_mut() else {
                continue;
            };
            if candidates.len() > limit {
                let total = candidates.len();
                candidates.truncate(limit);
                hit["candidates_total"] = total.into();
                hit["candidates_truncated"] = true.into();
            }
        }
    }
    let next = (offset + count < total).then(|| format!("{id}@{}", offset + count));
    Ok(serde_json::json!({
        "generation": set.generation,
        "coverage": set.coverage,
        "tokenizer": "o200k_base",
        "hits": hits,
        "next": next,
        "truncated": set.truncated
    }))
}

pub fn more(store: &Store, cursor: &str, limit: usize, budget: &OutputBudget) -> Result<String> {
    let cursor: ResultCursor = cursor.parse()?;
    page(
        store,
        &cursor.set.to_string(),
        cursor.offset_usize(),
        limit,
        budget,
    )
}
