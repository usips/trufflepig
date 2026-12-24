//! Pinned embeddings, shared inference, and bounded exact vector ranking.
//! Inputs contain source text only; callers join cached vectors to their read snapshot.
#![warn(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::print_stdout
)]

#[macro_use]
extern crate tp_kernel;

#[cfg(feature = "semantic")]
use std::cmp::Ordering;

mod content_identity;
pub use content_identity::{ContentKey, content_key, key_contract, sha256_hex};
#[cfg(feature = "semantic")]
pub mod embedding_store;
#[cfg(feature = "semantic")]
mod inference;
#[cfg(feature = "semantic")]
pub use inference::{
    RerankInferenceEngine, SemanticInferenceEngine, SemanticProviderConfig, run_gate, run_gpu_gate,
};

pub mod runtime_config;
pub mod semantic_error;
pub use semantic_error::SemanticError;
pub mod worker;

use semantic_error::Result;

#[cfg(feature = "semantic")]
pub mod query_vectors;
mod session;
pub use session::{ResidencySample, SemanticSession};
#[cfg(feature = "semantic")]
mod vector_codec;
mod verified_assets;
pub use verified_assets::VerifiedAssetDigests;

pub const MODEL_REVISION: &str = "516f4baf13dec4ddddda8631e019b5737c8bc250";
pub const DIMENSIONS: usize = 768;
/// Size budget of one vector store.
#[cfg(feature = "semantic")]
pub const STORE_BYTES: u64 = 5 * 1024 * 1024 * 1024;
pub const MODEL_NAME: &str = "jinaai/jina-embeddings-v2-base-code";
pub const INPUT_VERSION: &str = "source-only-mean-l2-v2-regions4096-max4096";

pub const RERANKER_NAME: &str = "rozgo/bge-reranker-v2-m3";
pub const RERANKER_REVISION: &str = "fbd57b17b4db111a9d16813bb08b4c804fac18e9";

/// Maximum documents scored in one rerank request.
pub const RERANK_MAX_DOCUMENTS: usize = 32;
/// Maximum bytes accepted for the rerank query and for each document.
pub const RERANK_MAX_DOCUMENT_BYTES: usize = 4096;
/// Maximum tokenized (query, document) pair length; tokenizer truncation stays on.
#[cfg(feature = "semantic")]
pub const RERANK_MAX_TOKENS: usize = 1024;
#[cfg(feature = "semantic")]
/// Length-sorted documents per reranker batch; each batch pads to its longest
/// pair, and larger batches measured slower with higher peak memory.
pub const RERANK_BATCH_SIZE: usize = 8;

/// Validates rerank admission bounds shared with the worker protocol. Defined
/// unconditionally so the worker protocol can enforce it without the
/// `semantic` feature.
pub fn check_rerank_bounds(query: &str, documents: &[impl AsRef<str>]) -> Result<()> {
    if documents.len() > RERANK_MAX_DOCUMENTS {
        return Err(coded!(
            RerankAdmission,
            "{} documents exceeds the limit of {RERANK_MAX_DOCUMENTS}",
            documents.len()
        )
        .into());
    }
    if query.len() > RERANK_MAX_DOCUMENT_BYTES {
        return Err(coded!(
            RerankAdmission,
            "query of {} bytes exceeds the limit of {RERANK_MAX_DOCUMENT_BYTES}",
            query.len()
        )
        .into());
    }
    for (index, document) in documents.iter().enumerate() {
        let document = document.as_ref();
        if document.len() > RERANK_MAX_DOCUMENT_BYTES {
            return Err(coded!(
                RerankAdmission,
                "document at index {index} is {} bytes, exceeding the limit of {RERANK_MAX_DOCUMENT_BYTES}",
                document.len()
            )
            .into());
        }
    }
    Ok(())
}

static MODEL_INITIALIZATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Counts actual process-local model loads, including explicit semantic checks.
pub fn model_initializations() -> u64 {
    MODEL_INITIALIZATIONS.load(std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone, Debug)]
pub struct Embedding(pub Box<[f32; DIMENSIONS]>);

const _: () = assert!(size_of::<Embedding>() == 8);
const _: () = assert!(size_of::<Option<Embedding>>() == 8);

impl std::ops::Deref for Embedding {
    type Target = [f32; DIMENSIONS];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Embedding {
    /// Wraps a heap-allocated embedding vector without placing it on the stack.
    pub fn from_box(values: Box<[f32; DIMENSIONS]>) -> Self {
        Self(values)
    }

    /// Borrows the embedding coordinates as a slice of length [`DIMENSIONS`].
    pub fn as_slice(&self) -> &[f32] {
        self.0.as_slice()
    }

    pub fn from_values(values: &[f32]) -> Result<Self> {
        if values.len() != DIMENSIONS || values.iter().any(|v| !v.is_finite()) {
            return Err(coded!(InvalidEmbedding, "expected 768 finite f32 values").into());
        }
        let norm = values
            .iter()
            .map(|v| f64::from(*v).powi(2))
            .sum::<f64>()
            .sqrt();
        if norm <= f64::EPSILON {
            return Err(coded!(InvalidEmbedding, "zero vector").into());
        }
        let boxed: Box<[f32; DIMENSIONS]> = values
            .iter()
            .map(|value| (f64::from(*value) / norm) as f32)
            .collect::<Box<[f32]>>()
            .try_into()
            .map_err(|_| {
                SemanticError::from(coded!(InvalidEmbedding, "expected 768 finite f32 values"))
            })?;
        Ok(Self(boxed))
    }

    #[cfg(feature = "semantic")]
    pub fn cosine(&self, other: &Self) -> f32 {
        self.0.iter().zip(other.0.iter()).map(|(a, b)| a * b).sum()
    }
}

#[cfg(feature = "semantic")]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SemanticHit {
    pub id: u64,
    pub score: f32,
}
#[cfg(feature = "semantic")]
impl Eq for SemanticHit {}
#[cfg(feature = "semantic")]
impl Ord for SemanticHit {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .score
            .total_cmp(&self.score)
            .then_with(|| self.id.cmp(&other.id))
    }
}
#[cfg(feature = "semantic")]
impl PartialOrd for SemanticHit {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub fn unavailable() -> SemanticError {
    coded!(
        SemanticUnavailable,
        "build with --features semantic-cuda (or semantic for CPU), install the pinned assets in evaluation/semantic_gate/model.json, configure inference.toml, then run semantic prepare"
    )
    .into()
}

#[cfg(not(feature = "semantic"))]
pub fn run_gate(_: &std::path::Path) -> Result<serde_json::Value> {
    Err(unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(feature = "semantic"))]
    #[test]
    fn semantic_disabled_is_actionable() {
        let error = run_gate(std::path::Path::new("unused")).unwrap_err();
        assert!(error.to_string().contains("semantic_unavailable"));
        assert!(error.to_string().contains("--features semantic"));
    }

    #[test]
    fn semantic_embedding_rejects_invalid_values() {
        assert!(Embedding::from_values(&[0.0; DIMENSIONS]).is_err());
        assert!(Embedding::from_values(&[f32::NAN; DIMENSIONS]).is_err());
        assert!(Embedding::from_values(&[1.0; 8]).is_err());
    }

    #[test]
    fn embedding_normalizes_and_exposes_boxed_coordinates() {
        let mut raw = vec![0.0_f32; DIMENSIONS];
        raw[0] = 3.0;
        raw[1] = 4.0;
        let embedding = Embedding::from_values(&raw).unwrap();
        assert_eq!(embedding.len(), DIMENSIONS);
        assert_eq!(embedding.as_slice().len(), DIMENSIONS);
        assert!((embedding[0] - 0.6).abs() < 1e-6);
        assert!((embedding[1] - 0.8).abs() < 1e-6);
        assert_eq!(embedding.as_slice()[2], 0.0);

        let wrapped = Embedding::from_box(embedding.0.clone());
        assert_eq!(wrapped.as_slice(), embedding.as_slice());
    }
}
