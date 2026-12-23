//! Budgeted rendering of one acquired source span. The token budget alone bounds the
//! page: rows are read only while their bytes could still fit it.
use super::{AcquiredSource, display_bytes, line_span, show_lines};
use crate::{index_error::Result, results::largest_fitting};
use serde_json::{Map, Value, json};
use tp_kernel::{coded_error::CodedContext, output_format::OutputFormat};
use tp_runtime::output::OutputBudget;

/// Source bytes a page may hold per budget token. Code averages about four; the cap cuts
/// off unbroken runs, whose tokenizing time grows with the square of their length.
const PAGE_BYTES_PER_TOKEN: usize = 16;

/// Renders the whole lines of `source` that fit `budget`, with a continuation when
/// lines remain. `metadata` keys join the response and may not replace its own.
pub fn render_owned(
    mut source: AcquiredSource,
    budget: &OutputBudget,
    metadata: &Value,
) -> Result<String> {
    let metadata = metadata
        .as_object()
        .with_coded_context(|| coded!(InvalidMetadata, "source metadata must be an object"))?;
    let (start, end) = (source.span.start_usize(), source.span.end_usize());
    let bytes = std::mem::take(&mut source.bytes);
    let handle = std::mem::take(&mut source.handle);
    let suffix = source
        .side
        .map(|side| format!(":{}", side.as_str()))
        .unwrap_or_default();
    let (first, last) = line_span(&bytes, start, end);
    let rows = candidate_rows(&bytes[start..end], start, first, budget.limit);
    let identity = identity_fields(source, metadata)?;
    let render = |count: usize| -> Result<String> {
        let shown_end = count
            .checked_sub(1)
            .and_then(|index| rows[index]["end"].as_u64())
            .map_or(start, |end| end as usize);
        let truncated = shown_end < end;
        let next = truncated.then(|| format!("read:{handle}{suffix}@{shown_end}"));
        let mut object = identity.clone();
        object.insert("lines".into(), rows[..count].into());
        object.insert("truncated".into(), truncated.into());
        object.insert("next".into(), next.into());
        let value = Value::Object(object);
        Ok(match budget.format {
            OutputFormat::Json => budget.encode(&value)?,
            OutputFormat::Lines => show_lines::show_text(&value, last),
        })
    };
    let whole = render(rows.len())?;
    if (!rows.is_empty() || start == end) && budget.fits(&whole) {
        return Ok(whole);
    }
    // Double first, so a long candidate list costs little more than the page it yields.
    let fits = |count: usize| render(count).map(|text| budget.fits(&text));
    let (mut low, mut high) = (0, rows.len().min(32));
    while high < rows.len() && fits(high)? {
        low = high;
        high = (high * 2).min(rows.len());
    }
    let count = low + largest_fitting(high - low, |extra| fits(low + extra))?;
    if count == 0 {
        return Err(coded!(
            BudgetTooSmall,
            "source line and response envelope do not fit"
        )
        .into());
    }
    render(count)
}

/// The leading rows of `span` to try against `limit` tokens: every row costs at least
/// one token, and a page holds at most `limit * PAGE_BYTES_PER_TOKEN` source bytes.
fn candidate_rows(span: &[u8], start: usize, first: usize, limit: usize) -> Vec<Value> {
    let byte_cap = limit.saturating_mul(PAGE_BYTES_PER_TOKEN);
    let mut rows = Vec::with_capacity(limit.min(256));
    let mut taken = 0;
    for (index, line) in span
        .split_inclusive(|&byte| byte == b'\n')
        .take(limit)
        .enumerate()
    {
        if taken + line.len() > byte_cap {
            break;
        }
        let (text, encoding) = display_bytes(line);
        let offset = start + taken;
        taken += line.len();
        rows.push(json!({"line":first+index,"start":offset,"end":start+taken,"text":text,"encoding":encoding}));
    }
    rows
}

/// Response fields that do not depend on how many rows fit.
fn identity_fields(
    source: AcquiredSource,
    metadata: &Map<String, Value>,
) -> Result<Map<String, Value>> {
    let mut object = Map::with_capacity(16 + metadata.len());
    object.insert("path".into(), source.path.into());
    object.insert("revision".into(), serde_json::to_value(source.revision)?);
    object.insert("verified".into(), source.verified.into());
    object.insert("start".into(), source.span.start_usize().into());
    object.insert("end".into(), source.span.end_usize().into());
    // Reserve the page fields, so metadata cannot supply them.
    object.insert("lines".into(), Value::Null);
    object.insert("truncated".into(), Value::Null);
    object.insert("next".into(), Value::Null);
    object.insert("tokenizer".into(), "o200k_base".into());
    if let Some(identity) = &source.historical {
        object.insert("historical".into(), serde_json::to_value(identity)?);
    }
    if !source.verified && source.historical.is_none() && !metadata.contains_key("source") {
        // An explicit path read returns the current file, not an indexed revision;
        // a caller serving other unverified bytes names them in metadata.
        object.insert("source".into(), "current_file".into());
    }
    if let Some(freshness) = source.freshness {
        object.insert("freshness".into(), freshness.into());
    }
    if let Some(selection) = source.definitions {
        object.insert("definitions".into(), selection.declarations.into());
        if selection.imports > 0 {
            object.insert("imports".into(), selection.imports.into());
        }
        object.insert("also".into(), selection.also.into());
        if let Some(import) = &selection.import {
            let via: Vec<_> = import
                .hops
                .iter()
                .map(|hop| json!({"site":hop.site,"path":hop.path,"reexport":hop.reexport}))
                .collect();
            object.insert(
                "import".into(),
                json!({"via":via,"followed":import.followed,"candidates":import.candidates}),
            );
        }
    }
    if !metadata.keys().all(|key| !object.contains_key(key)) {
        return Err(coded!(
            InvalidMetadata,
            "source metadata collides with response identity"
        )
        .into());
    }
    object.extend(metadata.clone());
    Ok(object)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{search::InvocationDirectory, source::acquisition, store::Store};
    use std::time::{Duration, Instant};

    fn lines_page(body: &str, target: &str, limit: usize) -> Result<String> {
        let root = tp_test_support::scratch_dir();
        let cache = tp_test_support::scratch_dir();
        std::fs::write(root.path().join("big.rs"), body).unwrap();
        let store = Store::unpublished(root.path(), cache.path())?;
        let origin = InvocationDirectory::root();
        let source =
            acquisition::acquire_current_path_without_cache(&store, target, None, &origin)?;
        let budget = OutputBudget::new(limit)?.with_format(OutputFormat::Lines);
        let text = render_owned(source, &budget, &json!({}))?;
        assert!(budget.fits(&text));
        Ok(text)
    }

    #[test]
    fn the_budget_alone_bounds_rows_and_the_page_names_the_next_range() {
        let body = "let value = 1;\n".repeat(900);
        let all = lines_page(&body, "path:big.rs:1-600", 20_000).unwrap();
        assert!(all.starts_with("big.rs lines 1-600\n"));
        assert!(!all.contains("next: "));

        let page = lines_page(&body, "path:big.rs:101-600", 1_000).unwrap();
        let header = page.lines().next().unwrap();
        let shown: usize = header.rsplit('-').next().unwrap().parse().unwrap();
        assert!(shown > 101 && shown < 600, "{header}");
        assert!(
            page.contains(&format!("\nnext: show path:big.rs:{}-600\n", shown + 1)),
            "{page}"
        );
        // One more row would not have fit, so the page is not needlessly short.
        let more = lines_page(&body, &format!("path:big.rs:101-{}", shown + 8), 1_000).unwrap();
        assert!(more.contains("next: "), "{more}");
    }

    #[test]
    fn candidate_rows_stay_within_the_budget_on_huge_input() {
        let many = b"x\n".repeat(1_000_000);
        assert_eq!(candidate_rows(&many, 0, 1, 500).len(), 500);
        let wide = [vec![b'a'; 5_000_000], b"\nshort\n".to_vec()].concat();
        assert!(candidate_rows(&wide, 0, 1, 2_500).is_empty());
        let rows = candidate_rows(&b"0123456789abcdef\n".repeat(100_000), 7, 1, 1_000);
        let held: usize = rows
            .iter()
            .map(|row| row["text"].as_str().unwrap().len())
            .sum();
        assert!(held <= 1_000 * PAGE_BYTES_PER_TOKEN);
        assert_eq!(rows[0]["start"], 7);
    }

    #[test]
    fn a_huge_file_and_a_huge_line_answer_quickly_within_budget() {
        let started = Instant::now();
        let page = lines_page(&"fn f() {}\n".repeat(1_000_000), "path:big.rs", 2_500).unwrap();
        assert!(page.len() < 2_500 * PAGE_BYTES_PER_TOKEN);
        let error = lines_page(&"a".repeat(8_000_000), "path:big.rs", 2_500).unwrap_err();
        assert!(
            error.to_string().starts_with("budget_too_small:"),
            "{error}"
        );
        assert!(started.elapsed() < Duration::from_secs(20));
    }
}
