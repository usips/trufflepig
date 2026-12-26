//! Feature-gated bridge to `tp-semantic` so default CPU-only builds compile
//! zero semantic inference, embedding cache, or reranker runtime code.

use std::time::Duration;
#[cfg(not(feature = "semantic"))]
use tp_runtime::query_deadline::{QueryDeadline, WorkerWait};

#[cfg(feature = "semantic")]
pub use tp_semantic::{
    Embedding, ResidencySample, SemanticSession, model_initializations, unavailable,
};

#[cfg(feature = "semantic")]
pub const RERANK_WINDOW: usize = tp_semantic::RERANK_MAX_DOCUMENTS;
#[cfg(feature = "semantic")]
pub const RERANK_BODY_CLAMP_BYTES: usize = tp_semantic::RERANK_MAX_DOCUMENT_BYTES;
#[cfg(feature = "semantic")]
pub const RERANK_DEADLINE: Duration = tp_semantic::worker::RERANK_DEADLINE;

#[cfg(not(feature = "semantic"))]
pub const RERANK_WINDOW: usize = 32;
#[cfg(not(feature = "semantic"))]
pub const RERANK_BODY_CLAMP_BYTES: usize = 4096;
#[cfg(not(feature = "semantic"))]
pub const RERANK_DEADLINE: Duration = Duration::from_millis(1500);

#[cfg(not(feature = "semantic"))]
pub fn model_initializations() -> u64 {
    0
}

#[cfg(not(feature = "semantic"))]
pub fn unavailable() -> crate::IndexError {
    coded!(
        SemanticUnavailable,
        "semantic feature is not enabled in this build"
    )
    .into()
}

#[cfg(not(feature = "semantic"))]
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ResidencySample {
    pub loaded: bool,
    pub idle_seconds: u64,
    pub process_resident_bytes: Option<u64>,
    pub unloaded: bool,
}

#[cfg(not(feature = "semantic"))]
#[derive(Clone, Debug)]
pub struct Embedding;

#[cfg(not(feature = "semantic"))]
#[derive(Default)]
pub struct SemanticSession {
    no_daemon: bool,
}

#[cfg(not(feature = "semantic"))]
impl SemanticSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_no_daemon(&mut self, no_daemon: bool) {
        self.no_daemon = no_daemon;
    }

    pub fn is_loaded(&self) -> bool {
        false
    }

    #[doc(hidden)]
    pub fn initializations(&self) -> u64 {
        0
    }

    pub fn prepare(
        &mut self,
        enabled: bool,
        _cache: &std::path::Path,
        _text: &str,
        _deadline: &QueryDeadline,
        _wait: &mut Option<WorkerWait>,
    ) -> crate::index_error::Result<Option<Embedding>> {
        if !enabled {
            return Ok(None);
        }
        Err(unavailable())
    }

    pub fn rerank(
        &self,
        _cache_identity: &std::path::Path,
        _query: &str,
        _documents: &[String],
        _deadline: &QueryDeadline,
        _wait: &mut Option<WorkerWait>,
    ) -> crate::index_error::Result<Vec<f32>> {
        if self.no_daemon {
            return Err(coded!(
                RerankUnavailable,
                "--no-daemon never contacts the inference worker"
            )
            .into());
        }
        Err(unavailable())
    }
}

#[cfg(all(test, not(feature = "semantic")))]
mod tests {
    #[test]
    fn semantic_disabled_falls_back_to_lexical_search() -> crate::index_error::Result<()> {
        let root = tp_test_support::try_scratch_dir()?;
        let cache = tp_test_support::try_scratch_dir()?;
        std::fs::write(
            root.path().join("source.rs"),
            b"// lexical fallback needle\n",
        )?;
        let mut store = crate::store::Store::open(root.path(), cache.path())?;
        store.index()?;

        let result = crate::search::search(
            &store,
            &crate::search::Query::parse("fallback needle")?,
            true,
            cache.path(),
        )?;
        assert!(
            result
                .hits
                .iter()
                .any(|hit| hit.path.as_ref() == "source.rs" && hit.provenance() == Some("phrase"))
        );
        assert_eq!(result.coverage["semantic_status"], "unavailable");
        Ok(())
    }
}
