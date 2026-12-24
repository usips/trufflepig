//! Loads the part of a stored set one page can show.

use crate::{index_error::Result, results::StoredResultSet, store::Store};

/// Loads a set with only the `limit` hits from `offset` expanded, so `hits[0]` is
/// the hit at `offset`; also returns how many hits the stored set holds.
pub(super) fn load_window(
    store: &Store,
    id: &str,
    offset: usize,
    limit: usize,
) -> Result<(StoredResultSet, usize)> {
    let packed = store.result_sets()?.load_packed(id)?;
    let total = packed.entries.len();
    if offset > total {
        return Err(coded!(InvalidCursor, "offset outside result set").into());
    }
    let end = total.min(offset.saturating_add(limit));
    let mut set = StoredResultSet {
        generation: packed.generation,
        hits: packed.entries.window(id, offset..end)?,
        coverage: packed.coverage,
        truncated: packed.truncated,
    };
    refresh_index_progress(store, &mut set)?;
    Ok((set, total))
}

fn refresh_index_progress(store: &Store, set: &mut StoredResultSet) -> Result<()> {
    if store
        .query_deadline()
        .is_some_and(|deadline| deadline.expired())
    {
        return Err(coded!(TimedOut, "query deadline expired").into());
    }
    if let Some(coverage) = set.coverage.as_object_mut() {
        coverage.remove("index_progress");
    }
    let progress = crate::store::read_index_progress(&store.root, store.results_cache());
    if store
        .query_deadline()
        .is_some_and(|deadline| deadline.expired())
    {
        return Err(coded!(TimedOut, "query deadline expired").into());
    }
    if let (Some(progress), Some(coverage)) = (progress, set.coverage.as_object_mut()) {
        coverage.insert("index_progress".into(), serde_json::to_value(progress)?);
    }
    Ok(())
}
