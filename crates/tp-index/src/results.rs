//! Immutable, persisted query snapshots. Missing IDs never resolve through newer sets.
use crate::index_error::Result;
use crate::store::Store;
use tp_kernel::identity::ResultHandle;
mod entries;
mod hit;
mod packed_entries;
mod page;
pub mod result_lines;
mod result_set_store;
mod stored_payload;
pub use entries::*;
pub use hit::{DefinitionTarget, Hit, HitExtras, Snippet};
pub use packed_entries::PackedEntries;
pub use page::{largest_fitting, snippet_page};
pub use page::{more, page};
pub(crate) use page::{stateless_page, stateless_page_members};
pub use result_set_store::{PackedResultSet, RESULTS_DATABASE, ResultSetStore};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::{Component, Path},
    time::{SystemTime, UNIX_EPOCH},
};
pub use stored_payload::{
    MAX_SET_BYTES, MAX_SETS, MAX_STORE_BYTES, OMITTED_HITS_KEY, decode, encode_bounded,
    eviction_sql, matched_hits, omitted_hits, omitted_hits_summary, record_omitted_hits,
};

/// Most bytes one set may take before compression.
pub const MAX_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_HITS: usize = 10_000;

#[derive(Debug, Serialize, Deserialize)]
pub struct ResultSet {
    pub generation: i64,
    pub coverage: Value,
    pub truncated: bool,
    pub hits: Vec<Hit>,
}

const COMPACT_NAME_LIMIT: usize = 96;

/// Optional parts of a compact hit, dropped (snippets first, then names) when a
/// page would otherwise not fit its budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HitDetail {
    pub names: bool,
    pub snippets: bool,
}

/// Render the locator portion of an immutable live hit, plus its snippet.
///
/// The stored hit keeps revisions, byte spans, and resolver evidence for
/// follow-up commands; pages expose coordinates and a one-line preview.
pub(crate) fn compact_hit(
    hit: &Hit,
    root: &Path,
    member: Option<&str>,
    detail: HitDetail,
) -> Result<Value> {
    let names = detail.names;
    let mut value = serde_json::Map::new();
    if !hit.handle.is_empty() {
        value.insert("handle".into(), hit.handle.as_ref().into());
    }
    if let Some(member) = member {
        value.insert("member".into(), member.into());
    }
    value.insert("file".into(), file_uri(root, &hit.path)?.into());
    value.insert("start_line".into(), hit.start_line.into());
    value.insert("end_line".into(), hit.end_line.into());
    if names && concise_name(&hit.name) {
        value.insert("name".into(), hit.name.as_ref().into());
    }
    if detail.snippets
        && let Some(snippet) = hit.snippet()
    {
        value.insert("snippet".into(), serde_json::to_value(snippet)?);
    }
    if let Some(resolution) = hit.resolution() {
        value.insert("resolution".into(), resolution.into());
    }
    if let Some(repeats) = hit.repeats {
        value.insert("repeats".into(), repeats.get().into());
    }
    if hit.differs {
        value.insert("differs".into(), true.into());
    }
    if let Some(target) = hit.target() {
        value.insert("target".into(), compact_target(target, root, names)?);
    }
    let candidates = hit.candidates();
    if !candidates.is_empty() {
        value.insert(
            "candidates".into(),
            candidates
                .iter()
                .map(|target| compact_target(target, root, names))
                .collect::<Result<Vec<_>>>()?
                .into(),
        );
    }
    Ok(Value::Object(value))
}

/// Render one persisted entry for a result page without changing its cache.
pub fn compact_entry(
    entry: &ResultEntry,
    root: &Path,
    member: Option<&str>,
    detail: HitDetail,
) -> Result<Value> {
    compact_entry_for_page(entry, root, member, detail, true)
}

/// Render an entry according to the result set's output contract.
pub(crate) fn compact_entry_for_page(
    entry: &ResultEntry,
    root: &Path,
    member: Option<&str>,
    detail: HitDetail,
    compact_live: bool,
) -> Result<Value> {
    match entry {
        ResultEntry::LiveSource(hit) if compact_live => compact_hit(hit, root, member, detail),
        _ => Ok(serde_json::to_value(entry)?),
    }
}

fn compact_target(target: &DefinitionTarget, root: &Path, names: bool) -> Result<Value> {
    let mut value = serde_json::Map::new();
    value.insert("file".into(), file_uri(root, &target.path)?.into());
    value.insert("start".into(), target.start.into());
    value.insert("end".into(), target.end.into());
    if names && concise_name(&target.name) {
        value.insert("name".into(), target.name.as_ref().into());
    }
    Ok(Value::Object(value))
}

pub(crate) fn concise_name(name: &str) -> bool {
    !name.is_empty() && name.chars().count() <= COMPACT_NAME_LIMIT
}

/// Return an absolute `file:` URI while preserving raw Unix path bytes.
pub(crate) fn file_uri(root: &Path, relative: &str) -> Result<String> {
    let relative = tp_kernel::path_codec::decode_path(relative)?;
    if !relative.is_relative() {
        return Err(coded!(ResultUnavailable, "stored path is absolute").into());
    }
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(coded!(ResultUnavailable, "stored path escapes repository root").into());
    }
    let encoded = tp_kernel::path_codec::encode_path(&root.join(relative));
    // `?` and `#` delimit URI query/fragment components, so escape them even
    // though they are safe in the root-relative CLI path encoding.
    let encoded = encoded.replace('?', "%3F").replace('#', "%23");
    Ok(format!("file://{encoded}"))
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn save(store: &Store, set: ResultSet) -> Result<String> {
    save_entries(
        store,
        set.generation,
        set.coverage,
        set.hits.into_iter().map(ResultEntry::LiveSource).collect(),
        set.truncated,
    )
}

/// Persists entries in the store's result-set database; see [`Store::result_sets`].
pub fn save_entries(
    store: &Store,
    generation: i64,
    coverage: Value,
    entries: Vec<ResultEntry>,
    truncated: bool,
) -> Result<String> {
    store.result_sets()?.save(StoredResultSet {
        generation,
        coverage,
        hits: entries,
        truncated,
    })
}

#[cfg(test)]
pub fn load(store: &Store, id: &str) -> Result<ResultSet> {
    let set = load_entries(store, id)?;
    let hits = set
        .hits
        .into_iter()
        .map(|entry| match entry {
            ResultEntry::LiveSource(hit) => Ok(hit),
            _ => Err(coded!(HistoricalResult, "expected live-source result set").into()),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(ResultSet {
        generation: set.generation,
        coverage: set.coverage,
        truncated: set.truncated,
        hits,
    })
}

pub fn load_entries(store: &Store, id: &str) -> Result<StoredResultSet> {
    store.result_sets()?.load(id)
}

pub fn handle(store: &Store, handle: &str) -> Result<(i64, Hit)> {
    let (generation, entry) = entry(store, handle)?;
    match entry {
        ResultEntry::LiveSource(hit) => Ok((generation, hit)),
        _ => Err(coded!(
            HistoricalResult,
            "historical entries are invalid for live context"
        )
        .into()),
    }
}

pub fn entry(store: &Store, handle: &str) -> Result<(i64, ResultEntry)> {
    let handle: ResultHandle = handle.parse()?;
    let set = store.result_sets()?.load_packed(&handle.set.to_string())?;
    let entry = set.entry(handle)?;
    Ok((set.generation, entry))
}

#[cfg(test)]
mod tests;
