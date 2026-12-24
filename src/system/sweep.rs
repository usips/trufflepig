//! Evicts default-base root caches whose recorded root was deleted or that went
//! unused for [`CACHE_IDLE_LIMIT`]; kept caches lose an index of an older schema
//! and stale `stage-*` directories. Only directories holding `index.sqlite3` or a
//! [`CACHE_ROOT_MARKER`] are candidates, a grace period protects caches being
//! created or written, and a root that may sit on an unmounted volume does not
//! count as deleted ([`vanished_root`]). Removals respect the daemon and writer leases.

mod cache_upkeep;
mod history_sweep;
mod unmarked_diagnostics;
mod vanished_root;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use std::{
    fs::{self, Metadata, OpenOptions},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

/// Time between router sweeps; the first runs at startup.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(600);
/// Caches modified within this window are never evicted.
pub const SWEEP_GRACE: Duration = Duration::from_secs(60);
/// Caches no store opened for this long are evicted; the next query rebuilds them.
pub const CACHE_IDLE_LIMIT: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const LOCK_WAIT: Duration = Duration::from_secs(3);
/// Names the root of a cache that may hold no index yet (a worktree cache whose
/// queries were answered through its parent's index); holds the encoded root.
pub const CACHE_ROOT_MARKER: &str = "cache-root";

/// Records `root` in `cache` so the sweep can evict it before any index exists.
pub fn record_cache_root(cache: &Path, root: &Path) {
    let marker = cache.join(CACHE_ROOT_MARKER);
    if !marker.exists() {
        let _ = fs::write(marker, tp_kernel::path_codec::encode_path(root));
    }
}

/// Why a whole cache was removed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvictionReason {
    RootDeleted,
    Idle,
}

/// One removed cache directory and the root it served.
#[derive(Clone, Debug, Serialize)]
pub struct Evicted {
    pub cache: PathBuf,
    pub root: PathBuf,
    pub reason: EvictionReason,
    pub daemon_stopped: bool,
}

/// What one sweep removed: whole caches, and in kept caches the indexes of older
/// schema revisions and stale stage directories, then rootless diagnostics and
/// histories of deleted repositories.
#[derive(Clone, Debug, Default, Serialize)]
pub struct SweepReport {
    pub evicted: Vec<Evicted>,
    pub removed_indexes: Vec<PathBuf>,
    pub removed_stages: Vec<PathBuf>,
    /// Idle caches that held only diagnostics and named no root.
    pub removed_diagnostics: Vec<PathBuf>,
    /// History caches of deleted repositories.
    pub removed_histories: Vec<PathBuf>,
    /// Diagnostics segments compressed after they closed.
    pub compressed_segments: usize,
    #[cfg(feature = "semantic")]
    pub vectors: tp_index::vector_upkeep::VectorUpkeep,
}

/// Pure over `base` and the user's `home`; never errors on one entry.
pub fn sweep(base: &Path, home: Option<&Path>, now: SystemTime, grace: Duration) -> SweepReport {
    let mut report = SweepReport::default();
    let Ok(entries) = fs::read_dir(base) else {
        return report;
    };
    for entry in entries.flatten() {
        let cache = entry.path();
        if !fs::metadata(&cache).is_ok_and(|metadata| metadata.is_dir()) {
            continue;
        }
        match evict_entry(base, home, &cache, now, grace) {
            Some(evicted) => report.evicted.push(evicted),
            None if unmarked_diagnostics::remove_unmarked_diagnostics(&cache, now) => {
                report.removed_diagnostics.push(cache);
            }
            None => {
                if remove_obsolete_index(&cache, now, grace) {
                    report.removed_indexes.push(cache.join("index.sqlite3"));
                }
                report.removed_stages.extend(remove_stale_stages(&cache));
            }
        }
    }
    report.compressed_segments = cache_upkeep::compress_diagnostics(base);
    report.removed_histories = history_sweep::sweep_histories(base, home, now, grace);
    #[cfg(feature = "semantic")]
    {
        report.vectors = cache_upkeep::maintain_vectors(base, home, now);
    }
    report
}

#[expect(
    clippy::print_stderr,
    reason = "router cache eviction diagnostic on stderr"
)]
fn evict_entry(
    base: &Path,
    home: Option<&Path>,
    cache: &Path,
    now: SystemTime,
    grace: Duration,
) -> Option<Evicted> {
    let directory = fs::metadata(cache).ok().filter(Metadata::is_dir)?;
    let index_path = cache.join("index.sqlite3");
    let marker_path = cache.join(CACHE_ROOT_MARKER);
    let indexed = fs::metadata(&index_path).ok().filter(Metadata::is_file);
    let record = match &indexed {
        Some(index) => index.clone(),
        None => fs::metadata(&marker_path).ok().filter(Metadata::is_file)?,
    };
    if modified_within(&directory, now, grace) || modified_within(&record, now, grace) {
        return None;
    }
    let root = match indexed {
        Some(_) => recorded_root(&index_path)?,
        None => tp_kernel::path_codec::decode_path(fs::read_to_string(&marker_path).ok()?.trim())
            .ok()?,
    };
    let reason = if vanished_root::root_deleted(&root, base, home) {
        EvictionReason::RootDeleted
    } else if idle(cache, now) {
        EvictionReason::Idle
    } else {
        return None;
    };
    let daemon_stopped = cache.join("daemon.sock").exists()
        && tp_runtime::daemon_transport::stop(cache)
            .is_ok_and(|reply| reply.contains("\"stopped\""));
    let _lock = acquire_daemon_lock(cache, LOCK_WAIT)?;
    fs::remove_dir_all(cache).ok()?;
    eprintln!(
        "trufflepig: evicted {} cache {} for root {}",
        match reason {
            EvictionReason::RootDeleted => "orphaned",
            EvictionReason::Idle => "idle",
        },
        cache.display(),
        root.display()
    );
    Some(Evicted {
        cache: cache.to_owned(),
        root,
        reason,
        daemon_stopped,
    })
}

/// Whether no store opened `cache` within the idle limit; a cache with no
/// recorded use, or one in the future, counts as used.
fn idle(cache: &Path, now: SystemTime) -> bool {
    tp_index::store::last_cache_use(cache)
        .and_then(|used| now.duration_since(used).ok())
        .is_some_and(|unused| unused >= CACHE_IDLE_LIMIT)
}

/// Removes an index only an older build could read. The root marker keeps the
/// remaining embeddings and diagnostics evictable; a running daemon defers it.
#[expect(
    clippy::print_stderr,
    reason = "router obsolete index cleanup diagnostics on stderr"
)]
fn remove_obsolete_index(cache: &Path, now: SystemTime, grace: Duration) -> bool {
    let index = cache.join("index.sqlite3");
    if !fs::metadata(&index).is_ok_and(|metadata| !modified_within(&metadata, now, grace))
        || !tp_index::store::has_obsolete_index(cache).unwrap_or(false)
    {
        return false;
    }
    let Some(root) = recorded_root(&index) else {
        return false;
    };
    let Some(_lock) = acquire_daemon_lock(cache, Duration::ZERO) else {
        return false;
    };
    record_cache_root(cache, &root);
    if !cache.join(CACHE_ROOT_MARKER).is_file() {
        return false;
    }
    match tp_index::store::remove_obsolete_index(cache) {
        Ok(removed) => {
            if removed {
                eprintln!("trufflepig: removed obsolete index {}", index.display());
            }
            removed
        }
        Err(error) => {
            eprintln!(
                "trufflepig: obsolete index cleanup failed in {}: {error:#}",
                cache.display()
            );
            false
        }
    }
}

#[expect(
    clippy::print_stderr,
    reason = "router stale stage cleanup diagnostics on stderr"
)]
fn remove_stale_stages(cache: &Path) -> Vec<PathBuf> {
    match tp_index::store::sweep_stale_stages(cache) {
        Ok(Some(removed)) => {
            for stage in &removed {
                eprintln!("trufflepig: removed stale stage {}", stage.display());
            }
            removed
        }
        Ok(None) => Vec::new(),
        Err(error) => {
            eprintln!(
                "trufflepig: stale stage cleanup failed in {}: {error:#}",
                cache.display()
            );
            Vec::new()
        }
    }
}

/// A missing or future modification time counts as recent.
fn modified_within(metadata: &Metadata, now: SystemTime, grace: Duration) -> bool {
    metadata.modified().ok().is_none_or(|modified| {
        now.duration_since(modified).is_ok_and(|age| age < grace) || now < modified
    })
}

fn recorded_root(index: &Path) -> Option<PathBuf> {
    let conn = Connection::open_with_flags(
        index,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(Duration::from_secs(1)).ok()?;
    let encoded: String = conn
        .query_row("SELECT value FROM meta WHERE key='root'", [], |row| {
            row.get(0)
        })
        .ok()?;
    tp_kernel::path_codec::decode_path(&encoded).ok()
}

/// Waits up to `wait` for a stopping daemon to release its lease; `None` defers removal.
fn acquire_daemon_lock(cache: &Path, wait: Duration) -> Option<fs::File> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(cache.join("daemon.lock"))
        .ok()?;
    let deadline = Instant::now() + wait;
    loop {
        if lock.try_lock().map_err(std::io::Error::from).is_ok() {
            return Some(lock);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests;
