//! Query preparation precedes source snapshots; root processes never own a model.
use super::Embedding;
use crate::semantic_error::Result;
use std::path::Path;
use tp_runtime::query_deadline::{QueryDeadline, WorkerWait};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ResidencySample {
    pub loaded: bool,
    pub idle_seconds: u64,
    pub process_resident_bytes: Option<u64>,
    pub unloaded: bool,
}

#[derive(Default)]
pub struct SemanticSession {
    no_daemon: bool,
}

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
        cache: &Path,
        text: &str,
        deadline: &QueryDeadline,
        wait: &mut Option<WorkerWait>,
    ) -> Result<Option<Embedding>> {
        *wait = None;
        if !enabled {
            return Ok(None);
        }
        let stage = deadline.optional_stage(super::worker::QUERY_DEADLINE);
        if stage.expired() {
            return Err(coded!(SemanticTimeout, "query expired before embedding").into());
        }
        let result = self.query(cache, text, &stage, wait);
        if stage.expired() && result.is_ok() {
            return Err(coded!(SemanticTimeout, "query embedding took too long").into());
        }
        result.map(Some)
    }

    #[cfg(feature = "semantic")]
    fn query(
        &self,
        directory: &Path,
        text: &str,
        deadline: &QueryDeadline,
        wait: &mut Option<WorkerWait>,
    ) -> Result<Embedding> {
        use super::{content_key, query_vectors};
        let key = content_key(text);
        let cache_locked = match query_vectors::get(directory, &key) {
            Ok(Some(vector)) => return Ok(vector),
            Ok(None) => false,
            Err(error) => error.is_sqlite_busy(),
        };
        if self.no_daemon {
            if cache_locked {
                return Err(coded!(
                    SemanticCacheLocked,
                    "cached query is temporarily unavailable"
                )
                .into());
            }
            return Err(coded!(
                SemanticPending,
                "query vector is not cached in --no-daemon mode"
            )
            .into());
        }
        let vector = super::worker::query_exchange::embed(directory, text, deadline, wait)?;
        if !deadline.expired() {
            let _ = query_vectors::put(directory, &key, &vector);
        }
        Ok(vector)
    }

    #[cfg(not(feature = "semantic"))]
    fn query(
        &self,
        _: &Path,
        _: &str,
        _: &QueryDeadline,
        _: &mut Option<WorkerWait>,
    ) -> Result<Embedding> {
        Err(super::unavailable())
    }

    /// Scores through the shared worker within the remaining rerank stage deadline.
    pub fn rerank(
        &self,
        cache_identity: &Path,
        query: &str,
        documents: &[String],
        deadline: &QueryDeadline,
        wait: &mut Option<WorkerWait>,
    ) -> Result<Vec<f32>> {
        *wait = None;
        if self.no_daemon {
            return Err(coded!(
                RerankUnavailable,
                "--no-daemon never contacts the inference worker"
            )
            .into());
        }
        #[cfg(feature = "semantic")]
        {
            super::worker::query_exchange::rerank(cache_identity, query, documents, deadline, wait)
        }
        #[cfg(not(feature = "semantic"))]
        {
            let _ = (cache_identity, query, documents, deadline);
            Err(super::unavailable())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expired_query_skips_cache_and_worker() -> Result<()> {
        let directory = tp_test_support::try_scratch_dir()?;
        let mut wait = None;
        let error = SemanticSession::new()
            .prepare(
                true,
                directory.path(),
                "query",
                &QueryDeadline::after(std::time::Duration::ZERO),
                &mut wait,
            )
            .unwrap_err();
        assert!(tp_kernel::coded_error::ErrorCode::SemanticTimeout.matches(&error));
        assert!(wait.is_none());
        Ok(())
    }

    #[test]
    fn semantic_disabled_does_not_create_cache() -> Result<()> {
        let directory = tp_test_support::try_scratch_dir()?;
        let absent = directory.path().join("absent");
        assert!(
            SemanticSession::new()
                .prepare(false, &absent, "query", &QueryDeadline::start(), &mut None)?
                .is_none()
        );
        assert!(!absent.exists());
        Ok(())
    }

    #[cfg(feature = "semantic")]
    #[test]
    fn semantic_no_daemon_reads_cached_query_without_model() -> Result<()> {
        use super::super::{content_key, query_vectors};
        let directory = tp_test_support::try_scratch_dir()?;
        let mut values = vec![0.0_f32; super::super::DIMENSIONS];
        values[0] = 1.0;
        let embedding = Embedding::from_values(&values)?;
        query_vectors::put(directory.path(), &content_key("cached"), &embedding)?;
        let mut session = SemanticSession::new();
        session.set_no_daemon(true);
        assert_eq!(
            session
                .prepare(
                    true,
                    directory.path(),
                    "cached",
                    &QueryDeadline::start(),
                    &mut None
                )?
                .unwrap()
                .0[0],
            1.0
        );
        assert!(
            session
                .prepare(
                    true,
                    directory.path(),
                    "missing",
                    &QueryDeadline::start(),
                    &mut None
                )
                .unwrap_err()
                .to_string()
                .contains("semantic_pending")
        );
        assert!(!session.is_loaded());
        Ok(())
    }
}
