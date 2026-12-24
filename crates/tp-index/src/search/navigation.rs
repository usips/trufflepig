//! Follow-up navigation over one snapshot: `refs`, `map`, and `ctx` relationships.
mod reference_sites;
mod structure_map;

pub use reference_sites::{
    REFERENCE_COVERAGE_KEYS, reference_hit_tier, reference_query, reference_summary,
    reference_target_name, references, refs_requires_cross_file_resolution,
    update_reference_counts,
};
pub(crate) use structure_map::nearest_paths;
pub use structure_map::{map, map_miss, outline_extracted};
use tp_kernel::coded_error::CodedContext;

use crate::{
    index_error::Result,
    results::{self, DefinitionTarget, Hit},
    store::Store,
};
use rusqlite::{OptionalExtension, params};
use std::collections::HashSet;
use tp_runtime::output::OutputBudget;

pub fn context(store: &Store, handle: &str, budget: &OutputBudget) -> Result<String> {
    let (generation, hit) = results::handle(store, handle)?;
    context_entry(store, generation, &hit, budget, &serde_json::json!({}))
}

pub fn context_entry(
    store: &Store,
    generation: i64,
    hit: &Hit,
    budget: &OutputBudget,
    metadata: &serde_json::Value,
) -> Result<String> {
    let metadata = metadata
        .as_object()
        .with_coded_context(|| coded!(InvalidMetadata, "context metadata must be an object"))?;
    let snapshot = store.conn.unchecked_transaction()?;
    if generation != store.generation()? {
        return Err(coded!(StaleResult, "graph generation changed; search again").into());
    }
    let current_revision: Option<String> = store
        .conn
        .query_row(
            "SELECT revision FROM files WHERE path=?1",
            [hit.path.as_ref()],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if current_revision.as_deref() != hit.revision() || current_revision.is_none() {
        return Err(coded!(
            StaleResult,
            "result source is outside current graph revision; search again"
        )
        .into());
    }
    let inheritance = super::inheritance_context::collect(store, hit)?;
    let direct_edges = direct_relationship_edges(store, hit)?;
    let mut edges = Vec::with_capacity(
        inheritance
            .relationships
            .len()
            .saturating_add(direct_edges.len()),
    );
    let mut seen = HashSet::with_capacity(
        inheritance
            .relationships
            .len()
            .saturating_add(direct_edges.len()),
    );
    for edge in inheritance
        .relationships
        .into_iter()
        .chain(direct_edges.iter().cloned())
    {
        if seen.insert(serde_json::to_string(&edge)?) {
            edges.push(edge);
        }
    }
    let total = edges.len();
    let mut truncated = inheritance.truncated || direct_edges.len() > 100;
    edges.truncate(100);
    truncated |= edges.len() < total;
    loop {
        let mut object = serde_json::Map::with_capacity(5 + metadata.len());
        object.insert("generation".into(), generation.into());
        object.insert("hit".into(), serde_json::to_value(hit)?);
        object.insert(
            "relationships".into(),
            serde_json::Value::Array(edges.clone()),
        );
        object.insert("truncated".into(), truncated.into());
        object.insert("tokenizer".into(), "o200k_base".into());
        if !metadata.keys().all(|key| !object.contains_key(key)) {
            return Err(coded!(
                InvalidMetadata,
                "context metadata collides with response identity"
            )
            .into());
        }
        object.extend(metadata.clone());
        let text = budget.encode(&serde_json::Value::Object(object))?;
        if budget.fits(&text) {
            snapshot.commit()?;
            return Ok(text);
        }
        if edges.pop().is_none() {
            return Err(coded!(BudgetTooSmall, "context envelope does not fit").into());
        }
        truncated = true;
    }
}

fn direct_relationship_edges(store: &Store, hit: &Hit) -> Result<Vec<serde_json::Value>> {
    let mut stmt = store.conn.prepare(
        "SELECT r.kind,r.provenance,f.path,r.start,r.end,r.source,r.target
         FROM relationships r JOIN files f ON f.id=r.file_id
         WHERE r.source IN (SELECT d.id FROM definitions d JOIN files f ON f.id=d.file_id
                            WHERE f.path=?1 AND d.start<=?2 AND d.end>=?3)
            OR r.target IN (SELECT d.id FROM definitions d JOIN files f ON f.id=d.file_id
                            WHERE f.path=?1 AND d.start<=?2 AND d.end>=?3)
         ORDER BY f.path,r.start,r.kind,r.source,r.target LIMIT 101",
    )?;
    let rows = stmt.query_map(
        params![hit.path.as_ref(), i64::from(hit.start), i64::from(hit.end)],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, Option<i64>>(6)?,
            ))
        },
    )?;
    let mut direct_edges = Vec::with_capacity(101);
    for row in rows {
        let (kind, provenance, path, start, end, source, target) = row?;
        let resolution = if kind == "inheritance_issue" {
            "unresolved"
        } else if kind.ends_with("_candidate") {
            "candidate"
        } else if target.is_some() {
            "resolved"
        } else {
            "unresolved"
        };
        direct_edges.push(serde_json::json!({
            "kind": kind,
            "resolution": resolution,
            "provenance": provenance,
            "path": path,
            "start": start,
            "end": end,
            "source": definition_target(store, source)?,
            "target": target.map(|id| definition_target(store, id)).transpose()?,
        }));
    }
    Ok(direct_edges)
}

pub(super) fn definition_target(store: &Store, id: i64) -> Result<DefinitionTarget> {
    Ok(store.conn.query_row(
        "SELECT f.path,f.revision,d.start,d.end,d.name FROM definitions d JOIN files f ON f.id=d.file_id WHERE d.id=?1",
        [id],
        |r| {
            Ok(DefinitionTarget::new(
                r.get_ref(0)?.as_str()?,
                r.get_ref(1)?.as_str()?,
                r.get::<_, i64>(2)? as usize,
                r.get::<_, i64>(3)? as usize,
                r.get_ref(4)?.as_str()?,
            ))
        },
    )?)
}

#[cfg(test)]
mod tests;
