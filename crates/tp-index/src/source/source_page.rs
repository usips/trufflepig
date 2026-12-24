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
        let mut message = "source line and response envelope do not fit".to_owned();
        if fits(0)? {
            let bytes_after = |length: usize| format!("read:{handle}{suffix}@{}", start + length);
            message.push_str(&skip_line_advice(
                &bytes[start..end],
                first,
                last,
                &Value::Object(identity),
                bytes_after,
            ));
        }
        return Err(coded!(BudgetTooSmall, "{message}").into());
    }
    render(count)
}

/// Names the leading line of `span` that no page holds and the `show` command that reads
/// on after it: the remaining range of a path read, else the same identity's cursor.
fn skip_line_advice(
    span: &[u8],
    first: usize,
    last: usize,
    identity: &Value,
    cursor_after: impl Fn(usize) -> String,
) -> String {
    let length = span
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(span.len(), |index| index + 1);
    let path = identity["path"].as_str().unwrap_or_default();
    let line = format!("; line {first} of `{path}` is {length} bytes");
    if length == span.len() {
        return format!("{line} and ends this read");
    }
    let target = show_lines::remaining_range(identity, first as u64, last)
        .unwrap_or_else(|| cursor_after(length));
    format!("{line}; continue after it with `show {target}`")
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
mod tests;
