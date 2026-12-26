//! Cross-encoder reranking narrows fused hit order within a bounded window.
//! Phrase hits, and an identifier query's evidence hits, stay ahead of other
//! hits; scores order each tier, and fused position breaks ties.
//! Bodies come from the indexed content of each hit's revision; a missing body
//! or a non-finite score sinks that hit below its tier's scored hits without
//! dropping it. A snapshot read error or scorer failure keeps the fused order.
use super::{
    Query,
    concept_query::ConceptQuery,
    file_ranking::{FileEvidence, FusionPolicy},
    path_prior::PathPrior,
    telemetry::{Lane, LaneOutcome, RetrievalTrace},
};
use crate::{
    index_error::Result,
    results::Hit,
    store::{Store, read_content, undamaged},
};
use rusqlite::OptionalExtension;
use std::{path::Path, time::Instant};
use tp_kernel::{coded_error::format_chain, short_text::lane_reason};
use tp_runtime::query_deadline::{QueryDeadline, WorkerWait};

#[cfg(test)]
mod tests;

/// Fused hits eligible for cross-encoder scoring, from the top of the fused order.
pub const RERANK_WINDOW: usize = crate::semantic_runtime::RERANK_WINDOW;

/// Scores documents within the stage deadline, recording waits even on failure.
pub trait RerankScorer {
    fn score(
        &self,
        cache_identity: &Path,
        query: &str,
        documents: &[String],
        deadline: &QueryDeadline,
        wait: &mut Option<WorkerWait>,
    ) -> Result<Vec<f32>>;
}

impl RerankScorer for crate::semantic_runtime::SemanticSession {
    fn score(
        &self,
        cache_identity: &Path,
        query: &str,
        documents: &[String],
        deadline: &QueryDeadline,
        wait: &mut Option<WorkerWait>,
    ) -> Result<Vec<f32>> {
        #[cfg(feature = "semantic")]
        {
            Ok(self.rerank(cache_identity, query, documents, deadline, wait)?)
        }
        #[cfg(not(feature = "semantic"))]
        {
            self.rerank(cache_identity, query, documents, deadline, wait)
        }
    }
}

const BODY_CLAMP_BYTES: usize = crate::semantic_runtime::RERANK_BODY_CLAMP_BYTES;

/// What one rerank stage reports as `rerank_status`, `rerank_reason`, and
/// `rerank_window` in coverage.
#[derive(Clone, Debug, PartialEq)]
pub enum RerankOutcome {
    /// Nothing to score: empty query text, no hits, or no readable bodies.
    Skipped,
    /// The fused order stands; the reason names the timeout or failure.
    Unavailable(String),
    /// The window was reordered; `scored` hits carried a finite score.
    Ready { scored: usize },
}

impl RerankOutcome {
    pub fn record(&self, coverage: &mut serde_json::Value) {
        match self {
            Self::Skipped => coverage["rerank_status"] = "skipped".into(),
            Self::Unavailable(reason) => {
                coverage["rerank_status"] = "unavailable".into();
                coverage["rerank_reason"] = lane_reason(reason).into();
            }
            Self::Ready { scored } => {
                coverage["rerank_status"] = "ready".into();
                coverage["rerank_window"] = (*scored).into();
            }
        }
    }
}

/// Reranks one root's fused hits in place within the query deadline's remainder.
#[expect(
    clippy::too_many_arguments,
    reason = "internal search pipeline stage takes borrowed store, policy, scorer, and output buffers"
)]
pub(super) fn apply(
    store: &Store,
    query_text: &str,
    policy: &FusionPolicy,
    cache: &Path,
    scorer: &dyn RerankScorer,
    hits: &mut [Hit],
    coverage: &mut serde_json::Value,
    trace: &mut RetrievalTrace,
    deadline: &QueryDeadline,
) {
    let window = hits.len().min(RERANK_WINDOW);
    let stage = RerankStage {
        query_text,
        policy,
        cache,
        scorer,
        deadline,
    };
    let window = &mut hits[..window];
    let (outcome, _) = stage.run(
        window,
        |hit| Some(hit),
        |hit| indexed_body(store, hit),
        trace,
    );
    outcome.record(coverage);
}

/// One rerank of the top of a ranking assembled outside one root's search (a
/// merged multi-root ranking, or a parent-index answer after its worktree
/// recheck). Reading bodies and scoring share one stage deadline.
pub struct FinalRerank<'a> {
    pub query: &'a Query,
    /// Worker scheduling identity for the request.
    pub cache: &'a Path,
    pub scorer: &'a dyn RerankScorer,
    pub deadline: &'a QueryDeadline,
}

impl FinalRerank<'_> {
    /// Reorders the first [`RERANK_WINDOW`] items in place. `hit_of` exposes
    /// each item's hit and `store_of` the store holding its indexed body; items
    /// without either stay unscored. Returns the outcome and, per reordered
    /// window position, whether that item scored.
    pub fn run<'s, T>(
        &self,
        items: &mut [T],
        hit_of: impl Fn(&T) -> Option<&Hit>,
        store_of: impl Fn(&T) -> Option<&'s Store>,
        trace: &mut RetrievalTrace,
    ) -> (RerankOutcome, Vec<bool>) {
        let text = &self.query.text;
        let prior = PathPrior::for_query(self.query);
        let policy = FusionPolicy {
            lane_weights: true,
            any_term_weight: 1.0,
            identifier_tier: ConceptQuery::parse(text).identifier.is_some(),
            prior: &prior,
            prior_from_lane: 0,
        };
        let stage = RerankStage {
            query_text: text,
            policy: &policy,
            cache: self.cache,
            scorer: self.scorer,
            deadline: self.deadline,
        };
        let window = items.len().min(RERANK_WINDOW);
        let body_of = |item: &T| match (hit_of(item), store_of(item)) {
            (Some(hit), Some(store)) => indexed_body(store, hit),
            _ => Ok(None),
        };
        stage.run(&mut items[..window], &hit_of, body_of, trace)
    }
}

/// One scorer request over a window: query, tier policy, worker identity, budget.
struct RerankStage<'a> {
    query_text: &'a str,
    policy: &'a FusionPolicy<'a>,
    cache: &'a Path,
    scorer: &'a dyn RerankScorer,
    deadline: &'a QueryDeadline,
}

impl RerankStage<'_> {
    /// Scores the window's readable bodies and reorders it by evidence tier,
    /// then descending score, then fused position.
    fn run<T>(
        &self,
        window: &mut [T],
        hit_of: impl Fn(&T) -> Option<&Hit>,
        mut body_of: impl FnMut(&T) -> Result<Option<String>>,
        trace: &mut RetrievalTrace,
    ) -> (RerankOutcome, Vec<bool>) {
        let started = Instant::now();
        let failed = |trace: &mut RetrievalTrace, reason: String| {
            trace.record(Lane::Rerank, started, &[], LaneOutcome::Failed, false);
            trace.explain_failure(Lane::Rerank, &reason);
            (RerankOutcome::Unavailable(reason), Vec::new())
        };
        let skipped = |trace: &mut RetrievalTrace| {
            trace.record(Lane::Rerank, started, &[], LaneOutcome::Complete, false);
            (RerankOutcome::Skipped, Vec::new())
        };
        if self.query_text.is_empty() || window.is_empty() {
            return skipped(trace);
        }
        let stage = self
            .deadline
            .optional_stage(crate::semantic_runtime::RERANK_DEADLINE);
        let timeout = || coded!(SemanticTimeout, "rerank deadline expired").to_string();
        let mut documents = Vec::with_capacity(window.len());
        let mut scored_positions = Vec::with_capacity(window.len());
        for (position, item) in window.iter().enumerate() {
            if stage.expired() {
                return failed(trace, timeout());
            }
            match body_of(item) {
                Ok(Some(body)) => {
                    documents.push(body);
                    scored_positions.push(position);
                }
                Ok(None) => {}
                Err(error) => return failed(trace, format_chain(&error)),
            }
        }
        if stage.expired() {
            return failed(trace, timeout());
        }
        if documents.is_empty() {
            return skipped(trace);
        }
        let scores = match self.scorer.score(
            self.cache,
            self.query_text,
            &documents,
            &stage,
            &mut trace.rerank_wait,
        ) {
            Ok(_) if stage.expired() => return failed(trace, timeout()),
            Ok(scores) if scores.len() != documents.len() => {
                let reason = coded!(
                    RerankWorker,
                    "score count mismatch: {} scores for {} documents",
                    scores.len(),
                    documents.len()
                );
                return failed(trace, reason.to_string());
            }
            Ok(scores) => scores,
            Err(error) => return failed(trace, format_chain(&error)),
        };
        let scored = self.reorder(window, &hit_of, &scored_positions, &scores);
        trace.record_ranked(
            Lane::Rerank,
            started,
            window.iter().filter_map(&hit_of),
            window.len(),
            LaneOutcome::Complete,
            false,
        );
        let count = scored.iter().filter(|&&scored| scored).count();
        (RerankOutcome::Ready { scored: count }, scored)
    }

    fn reorder<T>(
        &self,
        window: &mut [T],
        hit_of: impl Fn(&T) -> Option<&Hit>,
        scored_positions: &[usize],
        scores: &[f32],
    ) -> Vec<bool> {
        let mut window_scores: Vec<Option<f32>> = vec![None; window.len()];
        for (&position, &score) in scored_positions.iter().zip(scores.iter()) {
            window_scores[position] = score.is_finite().then_some(score);
        }
        let tier = |item: &T| {
            hit_of(item).map_or(u8::MAX, |hit| FileEvidence::of(hit, self.policy).tier())
        };
        let mut sources: Vec<usize> = (0..window.len()).collect();
        sources.sort_by(|&left, &right| {
            tier(&window[left])
                .cmp(&tier(&window[right]))
                .then_with(|| match (window_scores[left], window_scores[right]) {
                    (Some(left), Some(right)) => right.total_cmp(&left),
                    (left, right) => right.is_some().cmp(&left.is_some()),
                })
                .then_with(|| left.cmp(&right))
        });
        let scored: Vec<bool> = sources
            .iter()
            .map(|&source| window_scores[source].is_some())
            .collect();
        // `sources[target]` is the window position that belongs at `target`;
        // invert it into a swap-destination map before applying in place.
        let mut destinations = vec![0; window.len()];
        for (target, &source) in sources.iter().enumerate() {
            destinations[source] = target;
        }
        permute_in_place(window, &mut destinations);
        scored
    }
}

/// Reads a hit's clamped body from the indexed content of its revision (the
/// file's indexed revision when the hit carries none). A hit without readable
/// content, including one replaced from current source, yields `None`; only a
/// snapshot read error fails.
fn indexed_body(store: &Store, hit: &Hit) -> Result<Option<String>> {
    let published: Option<String> = match hit.revision() {
        Some(revision) => Some(revision.to_owned()),
        None => store
            .conn
            .prepare_cached("SELECT revision FROM files WHERE path=?1")?
            .query_row([hit.path.as_ref()], |row| row.get(0))
            .optional()?
            .flatten(),
    };
    let (start, end) = if hit.start == hit.end {
        (0, BODY_CLAMP_BYTES)
    } else {
        (hit.start_usize(), hit.end_usize())
    };
    let Some(revision) = published else {
        return Ok(None);
    };
    let source = undamaged(read_content(&store.conn, &revision))?;
    Ok(source.and_then(|source| {
        // A span past the end reads what is there, as `substr` would.
        let end = end.min(source.len());
        clamp_document(source.get(start..end).unwrap_or_default())
    }))
}

/// Clamps a body to `BODY_CLAMP_BYTES` on a UTF-8 char boundary. An empty
/// clamp (including a clamp that lands mid-way through the first character)
/// yields `None`, so the caller leaves that hit unscored.
pub(super) fn clamp_document(bytes: &[u8]) -> Option<String> {
    let clamped = &bytes[..bytes.len().min(BODY_CLAMP_BYTES)];
    let end = std::str::from_utf8(clamped)
        .err()
        .map(|error| error.valid_up_to())
        .unwrap_or(clamped.len());
    if end == 0 {
        return None;
    }
    Some(String::from_utf8_lossy(&clamped[..end]).into_owned())
}

/// Moves `slice[i]` to `destinations[i]` for every `i`, in place, by
/// following permutation cycles with swaps instead of cloning elements.
/// `destinations` is consumed as scratch space.
fn permute_in_place<T>(slice: &mut [T], destinations: &mut [usize]) {
    debug_assert_eq!(slice.len(), destinations.len());
    for i in 0..destinations.len() {
        while destinations[i] != i {
            let j = destinations[i];
            slice.swap(i, j);
            destinations.swap(i, j);
        }
    }
}
