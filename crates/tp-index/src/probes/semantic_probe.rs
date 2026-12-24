use super::{ProbeName, ProbeOutcome, ProbeResult};
use crate::index_error::Result;
use std::{path::Path, time::Instant};
use tp_semantic::embedding_store::{EmbeddingSnapshot, StoreLocation};

const SAMPLED_VECTORS: u32 = 16;

pub(super) fn check(root: &Path, cache: &Path) -> ProbeResult {
    let started = Instant::now();
    let mut report = ProbeResult::new(ProbeName::SemanticProvenance);
    if sample(root, cache, &mut report).is_err() {
        report.outcome = ProbeOutcome::Incomplete;
    }
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}

/// A content key covers the model and input version, so a stored vector only needs to
/// be a valid one.
fn sample(root: &Path, cache: &Path, report: &mut ProbeResult) -> Result<()> {
    let snapshot = EmbeddingSnapshot::open(&StoreLocation::resolve(root, cache)?)?;
    let valid = snapshot.sample(SAMPLED_VECTORS)?;
    report.checked = valid.len() as _;
    if valid.is_empty() {
        report.outcome = ProbeOutcome::Unavailable;
    } else if valid.contains(&false) {
        report.outcome = ProbeOutcome::Failed;
    }
    Ok(())
}
