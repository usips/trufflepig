use super::super::{
    DIMENSIONS, Embedding, INPUT_VERSION, MODEL_REVISION,
    content_identity::{MODEL_MANIFEST, NORMALIZATION},
};
use crate::semantic_error::{Result, SemanticError};
use crossbeam_utils::CachePadded;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};

const NORM_TOLERANCE: f64 = 0.001;

#[derive(Debug, Default)]
pub(super) struct CacheCounters {
    pub(super) corrupt_misses: CachePadded<AtomicU64>,
    pub(super) provenance_misses: CachePadded<AtomicU64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStatus {
    pub corrupt_misses: u64,
    pub provenance_misses: u64,
}

impl CacheCounters {
    pub(super) fn status(&self) -> CacheStatus {
        CacheStatus {
            corrupt_misses: self.corrupt_misses.load(Ordering::Relaxed),
            provenance_misses: self.provenance_misses.load(Ordering::Relaxed),
        }
    }

    pub(super) fn corrupt_miss(&self) {
        self.corrupt_misses.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn provenance_miss(&self) {
        self.provenance_misses.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) fn manifest_digest() -> String {
    format!("{:x}", Sha256::digest(MODEL_MANIFEST))
}

pub(super) fn encode(vector: &Embedding) -> Result<Box<[u8; DIMENSIONS * 4]>> {
    // Model callers may provide an unnormalized finite output. Normalize only
    // at the write boundary; reads validate persisted bytes before returning.
    let normalized = Embedding::from_values(vector.as_slice())?;
    let mut bytes = Vec::with_capacity(DIMENSIONS * 4);
    for value in normalized.iter() {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.into_boxed_slice().try_into().map_err(|_| {
        SemanticError::from(coded!(InvalidEmbedding, "encoded vector length mismatch"))
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal cache decoder validates all SQLite embedding provenance columns"
)]
pub(super) fn decode(
    bytes: &[u8],
    model_revision: Option<&str>,
    input_version: Option<&str>,
    dimensions: Option<i64>,
    normalization: Option<&str>,
    manifest: Option<&str>,
    expected_manifest: &str,
    counters: &CacheCounters,
) -> Option<Embedding> {
    if bytes.len() != DIMENSIONS * 4 {
        counters.corrupt_miss();
        return None;
    }
    let values: Box<[f32; DIMENSIONS]> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect::<Box<[f32]>>()
        .try_into()
        .ok()?;
    if validate_values(&values).is_err() {
        counters.corrupt_miss();
        return None;
    }
    if model_revision != Some(MODEL_REVISION)
        || input_version != Some(INPUT_VERSION)
        || dimensions != Some(DIMENSIONS as i64)
        || normalization != Some(NORMALIZATION)
        || manifest != Some(expected_manifest)
    {
        counters.provenance_miss();
        return None;
    }
    Some(Embedding::from_box(values))
}

fn validate_values(values: &[f32; DIMENSIONS]) -> Result<()> {
    if values.iter().any(|value| !value.is_finite()) {
        return Err(coded!(InvalidEmbedding, "cached vector contains non-finite values").into());
    }
    let norm = values
        .iter()
        .map(|value| f64::from(*value).powi(2))
        .sum::<f64>()
        .sqrt();
    if !norm.is_finite() || norm <= f64::EPSILON || (norm - 1.0).abs() > NORM_TOLERANCE {
        return Err(coded!(InvalidEmbedding, "cached vector is not unit normalized").into());
    }
    Ok(())
}
