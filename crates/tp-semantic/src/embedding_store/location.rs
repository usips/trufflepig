//! Chooses the store a root's vectors live in.
use crate::semantic_error::{Result, SemanticContext};
use std::{
    fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
};
use tp_kernel::path_codec::{decode_path, encode_path};

const STORES: &str = "objects";
/// Names the repository of a shared store, so the store can go when it is deleted.
const REPOSITORY: &str = "repository";

/// Directory of the vector store that serves one root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreLocation {
    directory: PathBuf,
    /// Common directory of the repository whose checkouts share the store.
    repository: Option<PathBuf>,
}

impl StoreLocation {
    /// The store for `root`, whose cache directory is `cache`: shared below the cache
    /// base by every checkout of a Git repository, and inside `cache` for other roots
    /// and for a cache the caller chose. Fails when Git membership cannot be told.
    pub fn resolve(root: &Path, cache: &Path) -> Result<Self> {
        let repository = if Self::is_default_cache(root, cache) {
            tp_runtime::git_runner::recorded_common_dir(root)?
        } else {
            None
        };
        let base = cache.parent();
        Ok(match (repository, base) {
            (Some(repository), Some(base)) => Self {
                directory: base.join(STORES).join(
                    blake3::hash(repository.as_os_str().as_bytes())
                        .to_hex()
                        .as_str(),
                ),
                repository: Some(repository),
            },
            _ => Self {
                directory: cache.to_owned(),
                repository: None,
            },
        })
    }

    /// Whether `cache` is the directory named after `root` in a cache base. One given
    /// by `--cache` is not, so its data stays inside it.
    pub fn is_default_cache(root: &Path, cache: &Path) -> bool {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
        cache.file_name().and_then(|name| name.to_str())
            == Some(blake3::hash(root.as_os_str().as_bytes()).to_hex().as_str())
    }

    /// Every shared store below the cache base `base`.
    pub fn shared_in(base: &Path) -> Vec<Self> {
        let entries = fs::read_dir(base.join(STORES)).into_iter().flatten();
        entries
            .flatten()
            .filter_map(|entry| {
                let directory = entry.path();
                let recorded = fs::read_to_string(directory.join(REPOSITORY)).ok()?;
                Some(Self {
                    directory,
                    repository: Some(decode_path(recorded.trim()).ok()?),
                })
            })
            .collect()
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn repository(&self) -> Option<&Path> {
        self.repository.as_deref()
    }

    pub(super) fn create(&self) -> Result<()> {
        fs::create_dir_all(&self.directory).context("create vector store directory")?;
        let Some(repository) = &self.repository else {
            return Ok(());
        };
        let marker = self.directory.join(REPOSITORY);
        if !marker.exists() {
            fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700))?;
            fs::write(marker, encode_path(repository))?;
        }
        Ok(())
    }
}
