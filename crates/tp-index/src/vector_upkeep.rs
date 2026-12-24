//! Keeps the vector stores of a cache base: moves vectors of older per-root caches
//! into them, deletes vectors no root uses, and drops stores of deleted repositories.
//! Contract: `docs/vector-stores.md`.

mod collection;
mod root_caches;

use crate::index_error::Result;
use fs2::FileExt;
use root_caches::{RootCache, StoreMembership};
use serde::Serialize;
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
};
use tp_semantic::embedding_store::{
    Collected, EmbeddingStore, LEGACY_DATABASE, LegacyImport, StoreLocation,
};

const IMPORT_LOCK: &str = "import.lock";

/// What one upkeep pass did.
#[derive(Clone, Debug, Default, Serialize)]
pub struct VectorUpkeep {
    pub moved: Vec<MovedVectors>,
    /// Older caches left in place, with the reason.
    pub kept: Vec<CacheReason>,
    pub collected: Vec<CollectedStore>,
    /// Stores nothing was deleted from because a root's needs are unknown.
    pub deferred: Vec<CacheReason>,
    pub removed_stores: Vec<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MovedVectors {
    pub cache: PathBuf,
    pub added: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CacheReason {
    pub cache: PathBuf,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CollectedStore {
    pub store: PathBuf,
    #[serde(flatten)]
    pub outcome: Collected,
}

/// Runs one pass over the default cache base at time `now` (Unix seconds).
/// `deleted` tells whether a repository's common directory was deleted.
pub fn maintain(base: &Path, now: i64, deleted: impl Fn(&Path) -> bool) -> VectorUpkeep {
    let mut report = VectorUpkeep::default();
    let caches = root_caches::list(base);
    adopt_workspace_queries(base, &mut report);
    for cache in &caches {
        if cache.path.join(LEGACY_DATABASE).is_file() {
            match move_vectors(cache, None) {
                Ok(moved) => report.record(cache, moved),
                Err(error) => report.kept.push(cache.because(error.to_string())),
            }
        }
    }
    for location in StoreLocation::shared_in(base) {
        if location.repository().is_some_and(&deleted) {
            if remove_store(&location).unwrap_or(false) {
                report.removed_stores.push(location.directory().to_owned());
            }
            continue;
        }
        let members: Vec<_> = caches
            .iter()
            .filter(|cache| match &cache.membership {
                StoreMembership::Store(store) => store == &location,
                StoreMembership::Unknown => true,
            })
            .collect();
        collection::collect(&location, &members, now, &mut report);
    }
    for cache in &caches {
        if let StoreMembership::Store(location) = &cache.membership
            && location.repository().is_none()
        {
            collection::collect(location, &[cache], now, &mut report);
        }
    }
    report
}

/// Prepares the store of `root` for a preparation that holds the lease of `cache`:
/// vectors any checkout of the repository computed before are moved in first, so they
/// are not computed again. Older caches that cannot be moved stay and are returned.
pub(crate) fn prepare_store(root: &Path, cache: &Path) -> Result<Vec<CacheReason>> {
    let location = StoreLocation::resolve(root, cache)?;
    // Opening repairs a damaged store even when there is nothing to move.
    drop(EmbeddingStore::open(&location)?);
    let mut report = VectorUpkeep::default();
    let own = RootCache {
        path: cache.to_owned(),
        membership: StoreMembership::Store(location.clone()),
    };
    let moved = move_vectors(&own, Some(cache))?;
    report.record(&own, moved);
    if location.repository().is_some()
        && let Some(base) = cache.parent()
    {
        for sibling in root_caches::list(base) {
            if sibling.path != cache
                && sibling.membership == own.membership
                && sibling.path.join(LEGACY_DATABASE).is_file()
            {
                let moved = move_vectors(&sibling, None)?;
                report.record(&sibling, moved);
            }
        }
    }
    Ok(report.kept)
}

/// Whether vectors of an older cache are being moved into the store of `root` now.
pub fn is_moving(root: &Path, cache: &Path) -> bool {
    let Ok(location) = StoreLocation::resolve(root, cache) else {
        return false;
    };
    let lock = location.directory().join(IMPORT_LOCK);
    lock.is_file() && matches!(FileLock::try_exclusive(&lock), Ok(None))
}

/// Copies an older cache's vectors into its store and then empties the old file,
/// unless a running preparation might still write there. `leased` names the cache
/// whose preparation lease the caller holds.
fn move_vectors(cache: &RootCache, leased: Option<&Path>) -> Result<LegacyImport> {
    let StoreMembership::Store(location) = &cache.membership else {
        return Ok(LegacyImport::Kept(
            "the repository of its root cannot be determined".into(),
        ));
    };
    if !cache.path.join(LEGACY_DATABASE).is_file() {
        return Ok(LegacyImport::Absent);
    }
    let mut store = EmbeddingStore::open(location)?;
    // One process copies; the others then find the import recorded.
    let _import = FileLock::exclusive(&location.directory().join(IMPORT_LOCK))?;
    let lease = if leased == Some(cache.path.as_path()) {
        None
    } else {
        FileLock::try_exclusive(&cache.path.join(crate::semantic_preparation::LEASE_FILE))?
    };
    let imported = store.import_legacy(&cache.path)?;
    if matches!(imported, LegacyImport::Moved { .. })
        && (lease.is_some() || leased == Some(cache.path.as_path()))
    {
        // A busy file is emptied by a later pass, which skips the recorded import.
        let _ = tp_runtime::sqlite_file::empty_in_place(&cache.path.join(LEGACY_DATABASE));
    }
    Ok(imported)
}

/// Workspace caches held only query vectors, which stay with the workspace.
fn adopt_workspace_queries(base: &Path, report: &mut VectorUpkeep) {
    let entries = std::fs::read_dir(base.join("workspaces"))
        .into_iter()
        .flatten();
    for cache in entries.flatten().map(|entry| entry.path()) {
        match tp_semantic::query_vectors::adopt_legacy_queries(&cache) {
            Ok(true) => {
                let _ = tp_runtime::sqlite_file::empty_in_place(&cache.join(LEGACY_DATABASE));
            }
            Ok(false) => {}
            Err(error) => report.kept.push(CacheReason {
                cache,
                reason: error.to_string(),
            }),
        }
    }
}

/// False while a collection or import runs.
fn remove_store(location: &StoreLocation) -> Result<bool> {
    let directory = location.directory();
    let held = [
        FileLock::try_exclusive(&directory.join(collection::LEASE_FILE))?,
        FileLock::try_exclusive(&directory.join(IMPORT_LOCK))?,
    ];
    if held.iter().any(Option::is_none) {
        return Ok(false);
    }
    std::fs::remove_dir_all(directory)?;
    Ok(true)
}

impl VectorUpkeep {
    fn record(&mut self, cache: &RootCache, imported: LegacyImport) {
        match imported {
            LegacyImport::Absent | LegacyImport::Moved { added: 0 } => {}
            LegacyImport::Moved { added } => self.moved.push(MovedVectors {
                cache: cache.path.clone(),
                added,
            }),
            LegacyImport::Kept(reason) => self.kept.push(cache.because(reason)),
        }
    }
}

struct FileLock(File);

impl FileLock {
    fn open(path: &Path) -> Result<File> {
        Ok(OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?)
    }

    fn exclusive(path: &Path) -> Result<Self> {
        let file = Self::open(path)?;
        FileExt::lock_exclusive(&file)?;
        Ok(Self(file))
    }

    fn try_exclusive(path: &Path) -> Result<Option<Self>> {
        let file = Self::open(path)?;
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => Ok(Some(Self(file))),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // A forked child may hold a copy until it execs, so closing is not enough.
        let _ = FileExt::unlock(&self.0);
    }
}

#[cfg(test)]
mod tests;
