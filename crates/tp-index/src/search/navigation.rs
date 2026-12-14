//! Follow-up navigation over one snapshot: `refs`, `map`, and `ctx` relationships.
mod reference_sites;
mod structure_map;

pub use reference_sites::{
    REFERENCE_COVERAGE_KEYS, reference_hit_tier, reference_query, reference_summary,
    reference_target_name, references, refs_requires_cross_file_resolution,
    update_reference_counts,
};
pub use structure_map::{map, map_miss, outline_extracted};
use tp_core::coded_error::CodedContext;

use crate::{
    results::{self, DefinitionTarget, Hit},
    store::Store,
};
use anyhow::{Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use std::collections::HashSet;
use tp_core::output::OutputBudget;

pub fn context(store: &Store, handle: &str, budget: &OutputBudget) -> Result<String> {
    let (generation, hit) = results::handle(store, handle)?;
    context_entry(store, generation, hit, budget, &serde_json::json!({}))
}

pub fn context_entry(
    store: &Store,
    generation: i64,
    hit: Hit,
    budget: &OutputBudget,
    metadata: &serde_json::Value,
) -> Result<String> {
    let metadata = metadata
        .as_object()
        .with_coded_context(|| coded!(InvalidMetadata, "context metadata must be an object"))?;
    let snapshot = store.conn.unchecked_transaction()?;
    if generation != store.generation()? {
        bail!(coded!(
            StaleResult,
            "graph generation changed; search again"
        ));
    }
    let current_revision: Option<String> = store
        .conn
        .query_row(
            "SELECT revision FROM files WHERE path=?1",
            [&hit.path],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if current_revision != hit.revision || current_revision.is_none() {
        bail!(coded!(
            StaleResult,
            "result source is outside current graph revision; search again"
        ));
    }
    let inheritance = super::inheritance_context::collect(store, &hit)?;
    let mut stmt=store.conn.prepare("SELECT r.kind,r.provenance,f.path,r.start,r.end,r.source,r.target FROM relationships r JOIN files f ON f.id=r.file_id WHERE r.source IN (SELECT d.id FROM definitions d JOIN files f ON f.id=d.file_id WHERE f.path=?1 AND d.start<=?2 AND d.end>=?3) OR r.target IN (SELECT d.id FROM definitions d JOIN files f ON f.id=d.file_id WHERE f.path=?1 AND d.start<=?2 AND d.end>=?3) ORDER BY f.path,r.start,r.kind,r.source,r.target LIMIT 101")?;
    let rows = stmt.query_map(params![hit.path, hit.start as i64, hit.end as i64], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, Option<i64>>(6)?,
        ))
    })?;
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
        direct_edges.push(serde_json::json!({"kind":kind,"resolution":resolution,"provenance":provenance,"path":path,"start":start,"end":end,"source":definition_target(store,source)?,"target":target.map(|id|definition_target(store,id)).transpose()?}));
    }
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
        let mut response = serde_json::json!({"generation":generation,"hit":hit,"relationships":edges,"truncated":truncated,"tokenizer":"o200k_base"});
        let object = response.as_object_mut().expect("context response object");
        ensure!(
            metadata.keys().all(|key| !object.contains_key(key)),
            coded!(
                InvalidMetadata,
                "context metadata collides with response identity"
            )
        );
        object.extend(metadata.clone());
        let text = budget.encode(&response)?;
        if budget.fits(&text) {
            drop(stmt);
            snapshot.commit()?;
            return Ok(text);
        }
        if edges.pop().is_none() {
            bail!(coded!(BudgetTooSmall, "context envelope does not fit"));
        }
        truncated = true;
    }
}

pub(super) fn definition_target(store: &Store, id: i64) -> Result<DefinitionTarget> {
    Ok(store.conn.query_row("SELECT f.path,f.revision,d.start,d.end,d.name FROM definitions d JOIN files f ON f.id=d.file_id WHERE d.id=?1",[id],|r|Ok(DefinitionTarget{path:r.get(0)?,revision:r.get(1)?,start:r.get::<_,i64>(2)? as usize,end:r.get::<_,i64>(3)? as usize,name:r.get(4)?}))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_context_preserves_provenance_and_rejects_generation_drift() {
        let root = tp_test_support::scratch_dir();
        let cache = tp_test_support::scratch_dir();
        std::fs::write(root.path().join("lib.rs"), "struct Engine {}\n").unwrap();
        let mut store = Store::open(root.path(), cache.path()).unwrap();
        store.index().unwrap();
        let mut set = map(&store, "").unwrap();
        let mut hit = set.hits.pop().unwrap();
        hit.handle = format!("{}:1", tp_core::identity::ResultSetId::generate());
        let metadata = serde_json::json!({"member":"engine"});
        let budget = OutputBudget::new(600).unwrap();
        let output =
            context_entry(&store, set.generation, hit.clone(), &budget, &metadata).unwrap();
        assert!(budget.fits(&output));
        let response: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(response["member"], "engine");
        assert_eq!(response["hit"]["handle"], hit.handle);

        assert!(
            context_entry(
                &store,
                set.generation,
                hit.clone(),
                &OutputBudget::new(1).unwrap(),
                &metadata
            )
            .unwrap_err()
            .to_string()
            .contains("budget_too_small")
        );
        std::fs::write(root.path().join("lib.rs"), "struct Replacement {}\n").unwrap();
        store.index().unwrap();
        assert!(
            context_entry(&store, set.generation, hit, &budget, &metadata)
                .unwrap_err()
                .to_string()
                .contains("stale_result")
        );
    }
}

#[cfg(test)]
mod xfcp_tests;
