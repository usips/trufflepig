//! User-wide inference runtime configuration.

use crate::semantic_error::{Result, SemanticContext};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tp_kernel::coded_error::CodedContext;

#[cfg(feature = "semantic")]
mod cuda_identity;

pub const DEFAULT_ARENA_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const CONFIG_DIRECTORY: &str = ".config/trufflepig";
const CONFIG_FILE: &str = "inference.toml";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InferenceProvider {
    #[default]
    Cpu,
    Cuda,
}

impl std::fmt::Display for InferenceProvider {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str(match self {
            Self::Cpu => "cpu",
            Self::Cuda => "cuda",
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InferenceConfig {
    pub provider: InferenceProvider,
    pub gpu_uuid: Option<String>,
    pub model_dir: Option<PathBuf>,
    pub runtime_library: Option<PathBuf>,
    pub cuda_preload_library: Option<PathBuf>,
    pub arena_bytes: u64,
    pub rerank_model_dir: Option<PathBuf>,
    pub rerank_gpu_uuid: Option<String>,
    /// Idle seconds after which the worker unloads a model; unset keeps both
    /// models resident. Omitted from the fingerprint when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_unload_seconds: Option<u64>,
}

impl Default for InferenceConfig {
    fn default() -> Self {
        Self {
            provider: InferenceProvider::Cpu,
            gpu_uuid: None,
            model_dir: None,
            runtime_library: None,
            cuda_preload_library: None,
            arena_bytes: DEFAULT_ARENA_BYTES,
            rerank_model_dir: None,
            rerank_gpu_uuid: None,
            idle_unload_seconds: None,
        }
    }
}

impl InferenceConfig {
    pub fn path() -> Result<PathBuf> {
        if let Some(path) = env::var_os("TRUFFLEPIG_INFERENCE_CONFIG") {
            let path = PathBuf::from(path);
            if !path.is_absolute() {
                return Err(coded!(
                    InferenceConfigInvalid,
                    "TRUFFLEPIG_INFERENCE_CONFIG must be absolute"
                )
                .into());
            }
            return Ok(path);
        }
        let home = env::var_os("HOME")
            .with_coded_context(|| coded!(InferenceConfigUnavailable, "HOME is unset"))?;
        Ok(PathBuf::from(home).join(CONFIG_DIRECTORY).join(CONFIG_FILE))
    }

    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        Self::from_path(&path)
    }

    pub fn from_path(path: &Path) -> Result<Self> {
        let mut config = match fs::read_to_string(path) {
            Ok(contents) => toml::from_str::<Self>(&contents)
                .with_context(|| format!("invalid inference config {}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("read inference config {}", path.display()));
            }
        };
        config.apply_environment_defaults();
        config.validate()?;
        Ok(config)
    }

    pub fn apply_environment_defaults(&mut self) {
        if self.model_dir.is_none() {
            self.model_dir = env::var_os("TRUFFLEPIG_MODEL_DIR").map(PathBuf::from);
        }
        if self.runtime_library.is_none() {
            self.runtime_library = env::var_os("ORT_DYLIB_PATH").map(PathBuf::from);
        }
        if self.cuda_preload_library.is_none() {
            self.cuda_preload_library =
                env::var_os("TRUFFLEPIG_CUDA_PRELOAD_LIBRARY").map(PathBuf::from);
        }
        if self.rerank_model_dir.is_none() {
            self.rerank_model_dir = env::var_os("TRUFFLEPIG_RERANK_MODEL_DIR").map(PathBuf::from);
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.arena_bytes == 0 {
            return Err(coded!(InferenceConfigInvalid, "arena_bytes must be positive").into());
        }
        if self.provider == InferenceProvider::Cuda
            && self.gpu_uuid.as_deref().is_none_or(str::is_empty)
        {
            return Err(coded!(InferenceConfigInvalid, "cuda requires gpu_uuid").into());
        }
        if self.rerank_gpu_uuid.is_some() && self.provider != InferenceProvider::Cuda {
            return Err(coded!(
                InferenceConfigInvalid,
                "rerank_gpu_uuid requires the cuda provider"
            )
            .into());
        }
        if self.rerank_gpu_uuid.is_some() && self.rerank_model_dir.is_none() {
            return Err(coded!(
                InferenceConfigInvalid,
                "rerank_gpu_uuid requires rerank_model_dir"
            )
            .into());
        }
        if self.idle_unload_seconds == Some(0) {
            return Err(coded!(
                InferenceConfigInvalid,
                "idle_unload_seconds must be positive"
            )
            .into());
        }
        Ok(())
    }

    /// How long a loaded model may sit idle before the worker unloads it;
    /// `None` keeps models resident for the worker's lifetime.
    pub fn idle_unload(&self) -> Option<Duration> {
        self.idle_unload_seconds.map(Duration::from_secs)
    }

    #[cfg(feature = "semantic")]
    pub fn model_dir(&self) -> Result<&Path> {
        Ok(self.model_dir.as_deref().with_coded_context(|| {
            coded!(
                SemanticUnavailable,
                "set model_dir in inference.toml or TRUFFLEPIG_MODEL_DIR"
            )
        })?)
    }

    #[cfg(feature = "semantic")]
    pub fn runtime_library(&self) -> Result<&Path> {
        Ok(self.runtime_library.as_deref().with_coded_context(|| {
            coded!(
                SemanticUnavailable,
                "set runtime_library in inference.toml or ORT_DYLIB_PATH"
            )
        })?)
    }

    #[cfg(feature = "semantic")]
    /// Resolve the configured UUID to the current CUDA ordinal at process start.
    pub fn cuda_device(&self) -> Result<Option<u32>> {
        if self.provider != InferenceProvider::Cuda {
            return Ok(None);
        }
        let wanted = self.gpu_uuid.as_deref().context("cuda requires gpu_uuid")?;
        Ok(Some(resolve_cuda_uuid(wanted)?))
    }

    /// True when a reranker model directory is configured.
    pub fn rerank_enabled(&self) -> bool {
        self.rerank_model_dir.is_some()
    }

    #[cfg(any(test, feature = "semantic"))]
    pub fn rerank_model_dir(&self) -> Result<&Path> {
        Ok(self.rerank_model_dir.as_deref().with_coded_context(|| {
            coded!(
                RerankUnavailable,
                "set rerank_model_dir in inference.toml or TRUFFLEPIG_RERANK_MODEL_DIR"
            )
        })?)
    }

    #[cfg(feature = "semantic")]
    /// Resolve the configured reranker UUID to its CUDA ordinal, falling back
    /// to the shared `gpu_uuid` when `rerank_gpu_uuid` is unset.
    pub fn rerank_cuda_device(&self) -> Result<Option<u32>> {
        if self.provider != InferenceProvider::Cuda {
            return Ok(None);
        }
        let wanted = self
            .rerank_gpu_uuid
            .as_deref()
            .or(self.gpu_uuid.as_deref())
            .context("cuda requires gpu_uuid")?;
        Ok(Some(resolve_cuda_uuid(wanted)?))
    }

    /// Comma-joined CUDA device UUIDs the process should expose, covering
    /// both the embedding and reranking devices when they differ. `None` on
    /// the CPU provider.
    pub fn cuda_visible_devices(&self) -> Option<String> {
        if self.provider != InferenceProvider::Cuda {
            return None;
        }
        let primary = self.gpu_uuid.as_deref()?;
        match self.rerank_gpu_uuid.as_deref() {
            Some(rerank) if rerank != primary => Some(format!("{primary},{rerank}")),
            _ => Some(primary.to_owned()),
        }
    }

    pub fn fingerprint(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"trufflepig-inference-config-v1");
        hash_bytes(&mut hasher, self.provider.to_string().as_bytes());
        hash_opt_bytes(&mut hasher, self.gpu_uuid.as_deref().map(str::as_bytes));
        hash_opt_path(&mut hasher, self.model_dir.as_deref());
        hash_opt_path(&mut hasher, self.runtime_library.as_deref());
        hash_opt_path(&mut hasher, self.cuda_preload_library.as_deref());
        hasher.update(&self.arena_bytes.to_le_bytes());
        hash_opt_path(&mut hasher, self.rerank_model_dir.as_deref());
        hash_opt_bytes(
            &mut hasher,
            self.rerank_gpu_uuid.as_deref().map(str::as_bytes),
        );
        if let Some(seconds) = self.idle_unload_seconds {
            hasher.update(&[1]);
            hasher.update(&seconds.to_le_bytes());
        }
        hasher.finalize().to_hex().to_string()
    }
}

fn hash_bytes(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hash_opt_bytes(hasher: &mut blake3::Hasher, bytes: Option<&[u8]>) {
    match bytes {
        None => {
            hasher.update(&[0]);
        }
        Some(bytes) => {
            hasher.update(&[1]);
            hash_bytes(hasher, bytes);
        }
    }
}

fn hash_opt_path(hasher: &mut blake3::Hasher, path: Option<&Path>) {
    hash_opt_bytes(hasher, path.map(|path| path.as_os_str().as_encoded_bytes()));
}

#[cfg(feature = "semantic")]
pub fn resolve_cuda_uuid(wanted: &str) -> Result<u32> {
    cuda_identity::resolve_cuda_uuid(wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_cpu_with_ten_gib_arena() {
        let config = InferenceConfig::default();
        assert_eq!(config.provider, InferenceProvider::Cpu);
        assert_eq!(config.arena_bytes, DEFAULT_ARENA_BYTES);
    }

    #[test]
    fn config_toml_round_trips_optional_runtime_paths() {
        let config = InferenceConfig {
            provider: InferenceProvider::Cuda,
            gpu_uuid: Some("GPU-test".into()),
            model_dir: Some("models".into()),
            runtime_library: Some("onnxruntime.so".into()),
            cuda_preload_library: Some("libcudnn.so.9".into()),
            arena_bytes: 123,
            rerank_model_dir: Some("reranker".into()),
            rerank_gpu_uuid: Some("GPU-rerank".into()),
            idle_unload_seconds: Some(600),
        };
        let parsed: InferenceConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(config, parsed);
    }

    #[test]
    fn models_stay_resident_unless_idle_unload_is_configured() {
        let resident = InferenceConfig::default();
        assert_eq!(resident.idle_unload(), None);
        assert!(
            !serde_json::to_string(&resident)
                .unwrap()
                .contains("idle_unload")
        );
        let config: InferenceConfig = toml::from_str("idle_unload_seconds = 900").unwrap();
        assert_eq!(config.idle_unload(), Some(Duration::from_secs(900)));
        let zero: InferenceConfig = toml::from_str("idle_unload_seconds = 0").unwrap();
        assert!(
            zero.validate()
                .unwrap_err()
                .to_string()
                .contains("idle_unload_seconds")
        );
    }

    #[test]
    fn cuda_requires_a_uuid() {
        let config = InferenceConfig {
            provider: InferenceProvider::Cuda,
            ..Default::default()
        };
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("gpu_uuid")
        );
    }

    #[test]
    fn rerank_gpu_uuid_requires_cuda_provider() {
        let config = InferenceConfig {
            provider: InferenceProvider::Cpu,
            rerank_gpu_uuid: Some("GPU-rerank".into()),
            ..Default::default()
        };
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("rerank_gpu_uuid")
        );
    }

    #[test]
    fn rerank_gpu_uuid_requires_rerank_model_dir() {
        let config = InferenceConfig {
            provider: InferenceProvider::Cuda,
            gpu_uuid: Some("GPU-test".into()),
            rerank_gpu_uuid: Some("GPU-rerank".into()),
            rerank_model_dir: None,
            ..Default::default()
        };
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("rerank_model_dir")
        );
    }

    #[test]
    fn cuda_visible_devices_is_none_for_cpu() {
        let config = InferenceConfig::default();
        assert_eq!(config.cuda_visible_devices(), None);
    }

    #[test]
    fn cuda_visible_devices_joins_distinct_uuids() {
        let config = InferenceConfig {
            provider: InferenceProvider::Cuda,
            gpu_uuid: Some("GPU-a".into()),
            rerank_gpu_uuid: Some("GPU-b".into()),
            ..Default::default()
        };
        assert_eq!(
            config.cuda_visible_devices(),
            Some("GPU-a,GPU-b".to_string())
        );
    }

    #[test]
    fn cuda_visible_devices_collapses_matching_uuids() {
        let config = InferenceConfig {
            provider: InferenceProvider::Cuda,
            gpu_uuid: Some("GPU-a".into()),
            rerank_gpu_uuid: Some("GPU-a".into()),
            ..Default::default()
        };
        assert_eq!(config.cuda_visible_devices(), Some("GPU-a".to_string()));
    }

    #[test]
    fn cuda_visible_devices_defaults_to_shared_uuid_without_rerank_override() {
        let config = InferenceConfig {
            provider: InferenceProvider::Cuda,
            gpu_uuid: Some("GPU-a".into()),
            ..Default::default()
        };
        assert_eq!(config.cuda_visible_devices(), Some("GPU-a".to_string()));
    }

    #[test]
    fn rerank_model_dir_reports_actionable_error_when_unset() {
        let config = InferenceConfig::default();
        assert!(!config.rerank_enabled());
        let error = config.rerank_model_dir().unwrap_err().to_string();
        assert!(error.contains("rerank_unavailable"));
        assert!(error.contains("TRUFFLEPIG_RERANK_MODEL_DIR"));
    }

    #[test]
    fn fingerprint_is_deterministic_and_accepts_non_utf8_paths() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let base = InferenceConfig::default();
        assert_eq!(base.fingerprint(), InferenceConfig::default().fingerprint());

        let with_idle = InferenceConfig {
            idle_unload_seconds: Some(600),
            ..InferenceConfig::default()
        };
        assert_ne!(base.fingerprint(), with_idle.fingerprint());

        let non_utf8 = InferenceConfig {
            model_dir: Some(PathBuf::from(OsString::from_vec(vec![b'/', 0xff, b'a']))),
            ..InferenceConfig::default()
        };
        assert_ne!(base.fingerprint(), non_utf8.fingerprint());
    }
}
