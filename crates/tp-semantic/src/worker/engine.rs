use super::super::Embedding;
#[cfg(feature = "semantic")]
use crate::semantic_error::SemanticContext;
use crate::{
    VerifiedAssetDigests,
    runtime_config::{InferenceConfig, InferenceProvider},
    semantic_error::Result,
};
use std::path::Path;
#[cfg(feature = "semantic")]
use tp_kernel::coded_error::{CodedContext, CodedFailureContext};

pub trait Engine: Send {
    fn embed_batch(&mut self, texts: &[String]) -> Result<Vec<Embedding>>;
}

/// A reranking model engine, opened and unloaded independently of `Engine`
/// so embedding and reranking can proceed concurrently on separate devices.
pub trait RerankEngine: Send {
    fn rerank(&mut self, query: &str, documents: &[String]) -> Result<Vec<f32>>;
}

#[cfg(feature = "semantic")]
struct ModelEngine {
    engine: crate::SemanticInferenceEngine,
    // Struct fields drop in declaration order, so the model releases its
    // provider before this process-global preload is closed.
    _preload: Option<DynamicLibraryGuard>,
}

#[cfg(feature = "semantic")]
struct DynamicLibraryGuard(*mut libc::c_void);

#[cfg(feature = "semantic")]
#[expect(
    unsafe_code,
    reason = "dlopen handle is an opaque OS token safe to transfer across threads"
)]
// SAFETY: `libc::dlclose` may be called from any thread once `ModelEngine` drops.
unsafe impl Send for DynamicLibraryGuard {}

#[cfg(feature = "semantic")]
impl Drop for DynamicLibraryGuard {
    fn drop(&mut self) {
        #[expect(unsafe_code, reason = "close preloaded CUDA library handle on drop")]
        // SAFETY: `self.0` is a valid handle returned by `libc::dlopen`, and `engine`
        // drops before `_preload` by Rust field drop order.
        unsafe {
            libc::dlclose(self.0);
        }
    }
}

#[cfg(feature = "semantic")]
fn preload_library(path: &Path) -> Result<DynamicLibraryGuard> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        crate::SemanticError::from(coded!(SemanticUnavailable, "invalid CUDA preload path"))
    })?;
    #[expect(
        unsafe_code,
        reason = "preload CUDA shared library with RTLD_GLOBAL before ORT init"
    )]
    // SAFETY: `path` is a valid NUL-terminated C string.
    let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
    if handle.is_null() {
        return Err(coded!(
            SemanticUnavailable,
            "cannot preload CUDA library {}",
            path.to_string_lossy()
        )
        .into());
    }
    Ok(DynamicLibraryGuard(handle))
}

#[cfg(feature = "semantic")]
impl Engine for ModelEngine {
    fn embed_batch(&mut self, texts: &[String]) -> Result<Vec<Embedding>> {
        self.engine
            .embed_batch_uncached(&texts.iter().map(String::as_str).collect::<Vec<_>>())
    }
}

/// Opens the embedding engine; `digests` lets a reload skip re-hashing
/// assets this owner already verified.
pub fn open_engine(
    config: &InferenceConfig,
    cache: &Path,
    digests: &mut VerifiedAssetDigests,
) -> Result<Box<dyn Engine>> {
    config.validate()?;
    match config.provider {
        InferenceProvider::Cpu => open_cpu(config, cache, digests),
        InferenceProvider::Cuda => open_cuda(config, cache, digests),
    }
}

#[cfg(feature = "semantic")]
fn open_cpu(
    config: &InferenceConfig,
    _cache: &Path,
    digests: &mut VerifiedAssetDigests,
) -> Result<Box<dyn Engine>> {
    let model = config
        .model_dir()
        .with_coded_cause(|| coded!(SemanticWorker, "model directory is not configured"))?;
    let provider = crate::SemanticProviderConfig::cpu().with_arena_max_bytes(config.arena_bytes);
    let engine = match config.runtime_library() {
        Ok(runtime) => {
            crate::SemanticInferenceEngine::open_with_runtime(model, provider, runtime, digests)?
        }
        Err(_) => crate::SemanticInferenceEngine::open_with_provider(model, provider, digests)?,
    };
    Ok(Box::new(ModelEngine {
        engine,
        _preload: None,
    }))
}

#[cfg(not(feature = "semantic"))]
fn open_cpu(
    _: &InferenceConfig,
    _: &Path,
    _: &mut VerifiedAssetDigests,
) -> Result<Box<dyn Engine>> {
    Err(crate::unavailable())
}

#[cfg(feature = "semantic")]
fn open_cuda(
    config: &InferenceConfig,
    _: &Path,
    digests: &mut VerifiedAssetDigests,
) -> Result<Box<dyn Engine>> {
    let ordinal = i32::try_from(
        config
            .cuda_device()?
            .context("cuda device is not configured")?,
    )
    .with_coded_context(|| coded!(CudaUnavailable, "device ordinal does not fit i32"))?;
    let model = config
        .model_dir()
        .with_coded_cause(|| coded!(SemanticWorker, "model directory is not configured"))?;
    let provider = embed_cuda_provider(ordinal, config.arena_bytes);
    let preload = config
        .cuda_preload_library
        .as_deref()
        .map(preload_library)
        .transpose()?;
    let engine = match config.runtime_library() {
        Ok(runtime) => {
            crate::SemanticInferenceEngine::open_with_runtime(model, provider, runtime, digests)?
        }
        Err(_) => crate::SemanticInferenceEngine::open_with_provider(model, provider, digests)?,
    };
    Ok(Box::new(ModelEngine {
        engine,
        _preload: preload,
    }))
}

#[cfg(not(feature = "semantic"))]
fn open_cuda(
    _: &InferenceConfig,
    _: &Path,
    _: &mut VerifiedAssetDigests,
) -> Result<Box<dyn Engine>> {
    Err(crate::unavailable())
}

#[cfg(feature = "semantic")]
struct ModelRerankEngine {
    engine: crate::RerankInferenceEngine,
    // Declared after `engine` so the model releases its provider before this
    // process-global preload is closed; see `ModelEngine`.
    _preload: Option<DynamicLibraryGuard>,
}

#[cfg(feature = "semantic")]
impl RerankEngine for ModelRerankEngine {
    fn rerank(&mut self, query: &str, documents: &[String]) -> Result<Vec<f32>> {
        let documents = documents.iter().map(String::as_str).collect::<Vec<_>>();
        self.engine.score(query, &documents)
    }
}

/// Opens the reranking engine configured by `rerank_model_dir`/`rerank_cuda_device`.
/// Independent of [`open_engine`] so the two models can load on different devices.
/// `digests` lets a reload skip re-hashing assets this owner already verified.
pub fn open_rerank_engine(
    config: &InferenceConfig,
    digests: &mut VerifiedAssetDigests,
) -> Result<Box<dyn RerankEngine>> {
    config.validate()?;
    if !config.rerank_enabled() {
        return Err(coded!(RerankUnavailable, "rerank_model_dir is not configured").into());
    }
    match config.provider {
        InferenceProvider::Cpu => open_rerank_cpu(config, digests),
        InferenceProvider::Cuda => open_rerank_cuda(config, digests),
    }
}

#[cfg(feature = "semantic")]
fn open_rerank_cpu(
    config: &InferenceConfig,
    digests: &mut VerifiedAssetDigests,
) -> Result<Box<dyn RerankEngine>> {
    let model = config.rerank_model_dir()?;
    let provider = crate::SemanticProviderConfig::cpu().with_arena_max_bytes(config.arena_bytes);
    let engine = match config.runtime_library() {
        Ok(runtime) => {
            crate::RerankInferenceEngine::open_with_runtime(model, provider, runtime, digests)?
        }
        Err(_) => crate::RerankInferenceEngine::open_with_provider(model, provider, digests)?,
    };
    Ok(Box::new(ModelRerankEngine {
        engine,
        _preload: None,
    }))
}

#[cfg(not(feature = "semantic"))]
fn open_rerank_cpu(
    _: &InferenceConfig,
    _: &mut VerifiedAssetDigests,
) -> Result<Box<dyn RerankEngine>> {
    Err(crate::unavailable())
}

#[cfg(feature = "semantic")]
fn open_rerank_cuda(
    config: &InferenceConfig,
    digests: &mut VerifiedAssetDigests,
) -> Result<Box<dyn RerankEngine>> {
    let ordinal = i32::try_from(
        config
            .rerank_cuda_device()?
            .context("cuda device is not configured")?,
    )
    .with_coded_context(|| coded!(CudaUnavailable, "device ordinal does not fit i32"))?;
    let model = config.rerank_model_dir()?;
    let provider = rerank_cuda_provider(ordinal, config.arena_bytes);
    let preload = config
        .cuda_preload_library
        .as_deref()
        .map(preload_library)
        .transpose()?;
    let engine = match config.runtime_library() {
        Ok(runtime) => {
            crate::RerankInferenceEngine::open_with_runtime(model, provider, runtime, digests)?
        }
        Err(_) => crate::RerankInferenceEngine::open_with_provider(model, provider, digests)?,
    };
    Ok(Box::new(ModelRerankEngine {
        engine,
        _preload: preload,
    }))
}

#[cfg(not(feature = "semantic"))]
fn open_rerank_cuda(
    _: &InferenceConfig,
    _: &mut VerifiedAssetDigests,
) -> Result<Box<dyn RerankEngine>> {
    Err(crate::unavailable())
}

/// The embedder keeps TF32 off: its vectors are cached and parity-gated.
#[cfg(feature = "semantic")]
fn embed_cuda_provider(ordinal: i32, arena_bytes: u64) -> crate::SemanticProviderConfig {
    crate::SemanticProviderConfig::cuda(ordinal).with_arena_max_bytes(arena_bytes)
}

/// Rerank scores are never cached, so the reranker enables TF32 for speed.
#[cfg(feature = "semantic")]
fn rerank_cuda_provider(ordinal: i32, arena_bytes: u64) -> crate::SemanticProviderConfig {
    crate::SemanticProviderConfig::cuda(ordinal)
        .with_arena_max_bytes(arena_bytes)
        .with_tf32(true)
}

#[cfg(all(test, feature = "semantic"))]
mod tests {
    use super::*;

    #[test]
    fn only_the_reranker_enables_tf32() {
        assert!(!embed_cuda_provider(0, 1).tf32);
        assert!(rerank_cuda_provider(0, 1).tf32);
        assert!(!crate::SemanticProviderConfig::cpu().tf32);
    }
}
