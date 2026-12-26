//! Request-owned observations of executed retrieval lanes, before result fusion.
use crate::{results::Hit, store::Coverage};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Instant};
use tp_runtime::query_deadline::WorkerWait;

const MAX_LANE_IDENTITIES: usize = 128;
const MAX_IDENTITY_BYTES: usize = 24 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    ExactIdentifier,
    IdentifierOccurrence,
    Phrase,
    AllTerms,
    Lexical,
    File,
    LiveRegex,
    Semantic,
    Rerank,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LaneOutcome {
    Complete,
    Partial,
    Failed,
}

impl LaneOutcome {
    pub(super) fn from_result<T>(result: &crate::index_error::Result<T>, partial: bool) -> Self {
        if result.is_err() {
            Self::Failed
        } else if partial {
            Self::Partial
        } else {
            Self::Complete
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RankedSourceIdentity {
    pub original_rank: usize,
    pub path: String,
    pub revision: Option<String>,
    pub start: usize,
    pub end: usize,
    pub kind: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LaneEvent {
    pub lane: Lane,
    pub elapsed_us: u64,
    pub outcome: LaneOutcome,
    pub candidate_count: usize,
    pub result_limit_reached: bool,
    pub candidates: Vec<RankedSourceIdentity>,
    pub candidate_records_omitted: usize,
    /// The whole error behind a failed lane, which pages shorten. Kept only by
    /// `detailed` diagnostics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Box<str>>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct RetrievalCoverage {
    pub index: Coverage,
    pub live_checked_files: Option<u64>,
    pub live_read_failures: Option<u64>,
    pub live_walk_failures: Option<u64>,
    pub semantic_total_regions: Option<u64>,
    pub semantic_regions: Option<u64>,
    pub semantic_failures: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RetrievalTrace {
    #[serde(skip)]
    enabled: bool,
    #[serde(skip)]
    retained_identity_bytes: usize,
    pub root_identity: String,
    pub generation: Option<i64>,
    pub query_preparation_us: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_wait: Option<WorkerWait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerank_wait: Option<WorkerWait>,
    pub coverage: Option<RetrievalCoverage>,
    pub lanes: Vec<LaneEvent>,
}

impl Default for RetrievalTrace {
    fn default() -> Self {
        Self {
            enabled: true,
            root_identity: String::new(),
            retained_identity_bytes: 0,
            generation: None,
            query_preparation_us: None,
            embedding_wait: None,
            rerank_wait: None,
            coverage: None,
            lanes: Vec::with_capacity(6),
        }
    }
}

impl RetrievalTrace {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            lanes: Vec::new(),
            root_identity: String::new(),
            retained_identity_bytes: 0,
            generation: None,
            query_preparation_us: None,
            embedding_wait: None,
            rerank_wait: None,
            coverage: None,
        }
    }

    pub(super) fn begin(&mut self, root: &Path) {
        self.lanes.clear();
        self.retained_identity_bytes = 0;
        self.generation = None;
        self.query_preparation_us = None;
        self.embedding_wait = None;
        self.rerank_wait = None;
        self.coverage = None;
        if self.enabled {
            self.root_identity = blake3::hash(tp_kernel::path_codec::encode_path(root).as_bytes())
                .to_hex()
                .to_string();
        }
    }

    pub(super) fn snapshot(&mut self, generation: i64, coverage: &serde_json::Value) {
        if !self.enabled {
            return;
        }
        self.generation = Some(generation);
        self.coverage =
            serde_json::from_value(coverage.clone())
                .ok()
                .map(|index| RetrievalCoverage {
                    index,
                    live_checked_files: coverage["live_checked_files"].as_u64(),
                    live_read_failures: coverage["live_read_failures"].as_u64(),
                    live_walk_failures: coverage["live_walk_failures"].as_u64(),
                    semantic_total_regions: coverage["semantic_total_regions"].as_u64(),
                    semantic_regions: coverage["semantic_regions"].as_u64(),
                    semantic_failures: coverage["semantic_failures"].as_u64(),
                });
    }

    pub(super) fn record(
        &mut self,
        lane: Lane,
        started: Instant,
        hits: &[Hit],
        outcome: LaneOutcome,
        result_limit_reached: bool,
    ) {
        self.record_ranked(
            lane,
            started,
            hits.iter(),
            hits.len(),
            outcome,
            result_limit_reached,
        );
    }

    /// Records a lane whose `candidate_count` ranked hits arrive as an iterator.
    pub(super) fn record_ranked<'h>(
        &mut self,
        lane: Lane,
        started: Instant,
        hits: impl Iterator<Item = &'h Hit>,
        candidate_count: usize,
        outcome: LaneOutcome,
        result_limit_reached: bool,
    ) {
        if !self.enabled {
            return;
        }
        let elapsed_us = elapsed_us(started);
        let mut candidates = Vec::with_capacity(candidate_count.min(MAX_LANE_IDENTITIES));
        for (i, hit) in hits.take(MAX_LANE_IDENTITIES).enumerate() {
            let identity = RankedSourceIdentity {
                original_rank: i + 1,
                path: hit.path.as_ref().to_owned(),
                revision: hit.revision().map(str::to_owned),
                start: hit.start_usize(),
                end: hit.end_usize(),
                kind: hit.kind.as_ref().to_owned(),
            };
            let bytes = serde_json::to_vec(&identity)
                .map(|bytes| bytes.len() + 1)
                .unwrap_or(usize::MAX);
            if bytes > MAX_IDENTITY_BYTES.saturating_sub(self.retained_identity_bytes) {
                break;
            }
            self.retained_identity_bytes += bytes;
            candidates.push(identity);
        }
        self.lanes.push(LaneEvent {
            lane,
            elapsed_us,
            outcome,
            candidate_count,
            result_limit_reached,
            candidate_records_omitted: candidate_count - candidates.len(),
            candidates,
            failure: None,
        });
    }

    /// Adds the whole error to the lane's last event, or a failed event when the
    /// lane never started.
    pub fn explain_failure(&mut self, lane: Lane, reason: &str) {
        if !self.enabled {
            return;
        }
        if !self.lanes.iter().any(|event| event.lane == lane) {
            self.record(lane, Instant::now(), &[], LaneOutcome::Failed, false);
            if let Some(event) = self.lanes.last_mut() {
                // A preparation failure spent no time executing the lane.
                event.elapsed_us = 0;
            }
        }
        if let Some(event) = self.lanes.iter_mut().rfind(|event| event.lane == lane) {
            event.failure = Some(reason.into());
        }
    }
}

pub(super) fn elapsed_us(started: Instant) -> u64 {
    started.elapsed().as_micros().min(u64::MAX as u128) as u64
}

#[cfg(test)]
mod tests;
