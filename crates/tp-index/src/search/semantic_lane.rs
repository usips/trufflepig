//! Cached vectors join current source bodies; retrieval never embeds source regions.
use super::{
    BoundPathFilter, Query,
    file_ranking::FusionPolicy,
    telemetry::{Lane, LaneOutcome, RetrievalTrace},
};
use crate::{
    index_error::Result,
    results::Hit,
    store::{Store, region_keys::RegionKeys},
};
use std::{path::Path, time::Duration};
use tp_kernel::{coded_error::format_chain, short_text::lane_reason};
use tp_runtime::query_deadline::QueryDeadline;
use tp_semantic::{Embedding, embedding_store::StoreLocation};

#[cfg(test)]
mod tests;

/// Longest scan of a root's vectors; a scan of 32,000 regions takes about 0.3 s once
/// its pages are cached.
const SCAN_BUDGET: Duration = Duration::from_secs(2);

/// The scan's share of a query: at most half of what is left, so a slow disk or store
/// never costs the lexical answer.
pub(super) fn scan_deadline(query: &QueryDeadline) -> QueryDeadline {
    query.optional_stage(SCAN_BUDGET)
}

/// Fuses cached-vector hits after the lexical order under `policy`. When `deadline`
/// ends the scan the lexical hits stand alone: the regions read so far follow file
/// order, not relevance.
#[expect(
    clippy::too_many_arguments,
    reason = "internal search pipeline stage takes borrowed store, query, vector, policy, and output buffers"
)]
pub(super) fn append(
    store: &Store,
    query: &Query,
    paths: &BoundPathFilter,
    cache: &Path,
    vector: &Embedding,
    policy: &FusionPolicy,
    hits: &mut Vec<Hit>,
    coverage: &mut serde_json::Value,
    trace: &mut RetrievalTrace,
    deadline: &QueryDeadline,
) -> Result<bool> {
    let started = std::time::Instant::now();
    let mut semantic_hits = Vec::new();
    // Retrieve into a staging value so a cache/SQLite failure cannot leave
    // callers with half-written semantic coverage or lose lexical results.
    let mut semantic_coverage = coverage.clone();
    let outcome = retrieve(
        store,
        query,
        paths,
        cache,
        vector,
        &mut semantic_hits,
        &mut semantic_coverage,
        deadline,
    );
    match outcome {
        Ok(truncated) => {
            trace.record(
                Lane::Semantic,
                started,
                &semantic_hits,
                if semantic_coverage["semantic_pending"].as_u64().unwrap_or(0) > 0 {
                    LaneOutcome::Partial
                } else {
                    LaneOutcome::Complete
                },
                truncated,
            );
            *coverage = semantic_coverage;
            if let Some(generation) = trace.generation {
                trace.snapshot(generation, coverage);
            }
            let lexical = std::mem::take(hits);
            *hits = super::file_ranking::fuse_search_file_lanes([lexical, semantic_hits], policy);
            Ok(truncated)
        }
        Err(error) => {
            coverage["semantic_status"] = "partial".into();
            let reason = format_chain(&error);
            coverage["semantic_reason"] = lane_reason(&reason).into();
            let failures = coverage["semantic_failures"].as_u64().unwrap_or(0);
            coverage["semantic_failures"] = failures.saturating_add(1).into();
            trace.record(Lane::Semantic, started, &[], LaneOutcome::Failed, false);
            trace.explain_failure(Lane::Semantic, &reason);
            if let Some(generation) = trace.generation {
                trace.snapshot(generation, coverage);
            }
            Ok(false)
        }
    }
}

fn check_scan_deadline(deadline: &QueryDeadline) -> Result<()> {
    if deadline.time_expired() {
        return Err(coded!(
            SemanticTimeout,
            "reading vectors took too long; lexical results only"
        )
        .into());
    }
    Ok(())
}

/// The store behind `cache`, which belongs to the root read from or to the root whose
/// index answers for it; both are checkouts of one repository.
fn vector_store(store: &Store, cache: &Path) -> Result<StoreLocation> {
    let root = if StoreLocation::is_default_cache(&store.root, cache) {
        &store.root
    } else {
        store.index_root()
    };
    Ok(StoreLocation::resolve(root, cache)?)
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal scan takes the borrowed state of its search stage"
)]
fn retrieve(
    store: &Store,
    query: &Query,
    paths: &BoundPathFilter,
    directory: &Path,
    vector: &Embedding,
    hits: &mut Vec<Hit>,
    coverage: &mut serde_json::Value,
    deadline: &QueryDeadline,
) -> Result<bool> {
    use std::collections::BinaryHeap;
    use tp_semantic::{SemanticHit, embedding_store::EmbeddingSnapshot};
    const FILE_LIMIT: usize = 1000;
    check_scan_deadline(deadline)?;
    let vectors = EmbeddingSnapshot::open(&vector_store(store, directory)?)?;
    let mut statement = store.conn.prepare(&format!(
        "SELECT r.id,r.file_id,f.revision,r.start,r.end,r.content_key FROM regions r JOIN files f ON f.id=r.file_id
         WHERE f.revision IS NOT NULL{}
         AND (?1='' OR f.language=?1) AND (?2='' OR r.kind=?2) ORDER BY r.file_id,r.id",
        paths.sql_clause("f.path")
    ))?;
    let mut rows = statement.query(rusqlite::params![query.language, query.kind])?;
    let mut keys = RegionKeys::new(&store.conn)?;
    let mut heap = BinaryHeap::with_capacity(FILE_LIMIT + 1);
    let mut previous_file = None;
    let mut best: Option<SemanticHit> = None;
    let mut embedded = 0_u64;
    let mut pending = 0_u64;
    let mut complete_files = 0_u64;
    let mut ranked_files = 0;
    let mut missing = false;
    let retain = |heap: &mut BinaryHeap<SemanticHit>, hit: SemanticHit| {
        heap.push(hit);
        if heap.len() > FILE_LIMIT {
            heap.pop();
        }
    };
    while let Some(row) = rows.next()? {
        check_scan_deadline(deadline)?;
        let id = row.get::<_, i64>(0)? as u64;
        let file: i64 = row.get(1)?;
        let key = keys.key(
            row.get_ref(5)?
                .as_blob_or_null()
                .map_err(rusqlite::Error::from)?,
            row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?,
            row.get(3)?,
            row.get(4)?,
        )?;
        if previous_file != Some(file) {
            if previous_file.is_some() && !missing {
                complete_files += 1;
            }
            if let Some(hit) = best.take() {
                retain(&mut heap, hit);
                ranked_files += 1;
            }
            previous_file = Some(file);
            missing = false;
        }
        if let Some(candidate) = vectors.get(&key)? {
            embedded += 1;
            let hit = SemanticHit {
                id,
                score: vector.cosine(&candidate),
            };
            if best.is_none_or(|old| {
                hit.score > old.score || (hit.score == old.score && hit.id < old.id)
            }) {
                best = Some(hit);
            }
        } else {
            pending += 1;
            missing = true;
        }
    }
    if previous_file.is_some() && !missing {
        complete_files += 1;
    }
    if let Some(hit) = best {
        retain(&mut heap, hit);
        ranked_files += 1;
    }
    let mut ranked = heap.into_vec();
    ranked.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    let mut statement = store.conn.prepare(
        "SELECT f.path,f.revision,r.start,r.end,r.name,r.kind,NULL,'semantic'
         FROM regions r JOIN files f ON f.id=r.file_id JOIN contents c ON c.revision=f.revision WHERE r.id=?1")?;
    let mut hit_rows = super::HitRowReader::new(store)?;
    hits.reserve(ranked.len());
    for hit in ranked {
        check_scan_deadline(deadline)?;
        hits.push(statement.query_row([hit.id as i64], |row| hit_rows.read(row))?);
    }
    check_scan_deadline(deadline)?;
    coverage["semantic_files"] = complete_files.into();
    coverage["semantic_total_regions"] = (embedded + pending).into();
    coverage["semantic_regions"] = embedded.into();
    coverage["semantic_pending"] = pending.into();
    coverage["semantic_failures"] = vectors.invalid_vectors().into();
    coverage["semantic_scope"] = "query_filters".into();
    coverage["semantic_status"] = if pending == 0 { "ready" } else { "partial" }.into();
    Ok(ranked_files > FILE_LIMIT)
}
