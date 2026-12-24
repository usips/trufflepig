//! Follow-up navigation over one snapshot: `refs`, `map`, and `ctx` relationships.
mod reference_sites;
mod site_filter;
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
    store::{Store, call_edges},
};
use rusqlite::{OptionalExtension, params};
use std::collections::HashSet;
use tp_runtime::output::OutputBudget;

/// Edges read per hit; one more than a `ctx` answer shows, to detect truncation.
const MAX_DIRECT_EDGES: usize = 101;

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

/// One edge row, ordered as `ctx` lists edges.
#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct DirectEdge {
    path: Box<str>,
    start: i64,
    kind: Box<str>,
    source: i64,
    target: Option<i64>,
    end: i64,
    provenance: Box<str>,
}

/// Rows of `relationships` with either end at a definition containing the hit,
/// merged with the calls that only the file's facts hold.
fn direct_relationship_edges(store: &Store, hit: &Hit) -> Result<Vec<serde_json::Value>> {
    let mut stmt = store.conn.prepare(
        "WITH ends AS MATERIALIZED (
             SELECT d.id FROM files f
             JOIN definitions d ON d.id BETWEEN f.first_definition AND f.last_definition
             WHERE f.path=?1 AND d.start<=?2 AND d.end>=?3)
         SELECT f.path,r.start,r.kind,r.source,r.target,r.end,r.provenance
         FROM (SELECT rowid FROM relationships WHERE source IN (SELECT id FROM ends)
               UNION SELECT rowid FROM relationships WHERE target IN (SELECT id FROM ends)) direct
         JOIN relationships r ON r.rowid=direct.rowid JOIN files f ON f.id=r.file_id
         ORDER BY f.path,r.start,r.kind,r.source,r.target LIMIT ?4",
    )?;
    let rows = stmt.query_map(
        params![
            hit.path.as_ref(),
            i64::from(hit.start),
            i64::from(hit.end),
            MAX_DIRECT_EDGES as i64
        ],
        |row| {
            Ok(DirectEdge {
                path: row.get(0)?,
                start: row.get(1)?,
                kind: row.get(2)?,
                source: row.get(3)?,
                target: row.get(4)?,
                end: row.get(5)?,
                provenance: row.get(6)?,
            })
        },
    )?;
    let mut edges = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    let calls = call_edges(&store.conn, &hit.path, hit.start, hit.end)?;
    edges.extend(calls.into_iter().map(|call| DirectEdge {
        path: hit.path.clone(),
        start: i64::from(call.start),
        kind: "calls".into(),
        source: call.source,
        target: call.target,
        end: i64::from(call.end),
        provenance: call.provenance,
    }));
    edges.sort_unstable();
    edges.truncate(MAX_DIRECT_EDGES);
    edges
        .into_iter()
        .map(|edge| {
            let resolution = if edge.kind.as_ref() == "inheritance_issue" {
                "unresolved"
            } else if edge.kind.ends_with("_candidate") {
                "candidate"
            } else if edge.target.is_some() {
                "resolved"
            } else {
                "unresolved"
            };
            Ok(serde_json::json!({
                "kind": edge.kind,
                "resolution": resolution,
                "provenance": edge.provenance,
                "path": edge.path,
                "start": edge.start,
                "end": edge.end,
                "source": definition_target(store, edge.source)?,
                "target": edge.target.map(|id| definition_target(store, id)).transpose()?,
            }))
        })
        .collect()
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
