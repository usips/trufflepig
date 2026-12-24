//! Root caches below a cache base and the store each one's vectors belong to.
use super::CacheReason;
use rusqlite::{Connection, OpenFlags};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tp_semantic::embedding_store::StoreLocation;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StoreMembership {
    Store(StoreLocation),
    /// The root is not recorded, or its repository cannot be read now, as on an
    /// unmounted volume. It may belong to any store.
    Unknown,
}

pub(super) struct RootCache {
    pub path: PathBuf,
    pub membership: StoreMembership,
}

impl RootCache {
    pub fn because(&self, reason: impl Into<String>) -> CacheReason {
        CacheReason {
            cache: self.path.clone(),
            reason: reason.into(),
        }
    }
}

pub(super) fn list(base: &Path) -> Vec<RootCache> {
    let entries = fs::read_dir(base).into_iter().flatten().flatten();
    entries
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|name| {
                name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        })
        .map(|entry| {
            let path = entry.path();
            // A name that does not match the root says nothing about where the vectors
            // of the cache are, so it must not pass for a cache with its own store.
            let membership = recorded_root(&path)
                .filter(|root| StoreLocation::is_default_cache(root, &path))
                .and_then(|root| StoreLocation::resolve(&root, &path).ok())
                .map_or(StoreMembership::Unknown, StoreMembership::Store);
            RootCache { path, membership }
        })
        .collect()
}

/// The root named by the cache's marker, else by its index.
fn recorded_root(cache: &Path) -> Option<PathBuf> {
    let marker = fs::read_to_string(cache.join("cache-root")).ok();
    let encoded = marker.or_else(|| {
        let index = cache.join("index.sqlite3");
        Connection::open_with_flags(index, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?
            .query_row("SELECT value FROM meta WHERE key='root'", [], |row| {
                row.get(0)
            })
            .ok()
    })?;
    tp_kernel::path_codec::decode_path(encoded.trim()).ok()
}
