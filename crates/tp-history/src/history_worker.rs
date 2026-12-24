//! One history worker per cache/common-directory pair, leased by root daemons.

mod heartbeat;
mod registration;
#[cfg(test)]
mod tests;
mod tip_watch;
pub use heartbeat::Heartbeat;
pub use registration::RegistrationLease;
use registration::active_roots;
use tp_kernel::coded_error::CodedContext;

use super::{Result, history_error::HistoryContext};
use std::fs::{self, File, OpenOptions};
use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tp_runtime::background_process::{
    BackgroundChild, BackgroundOwner, current_background_executable, spawn_background_for,
};
use tp_runtime::git_runner::GitRepository;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
// Named with the database schema: an older worker indexes only its own database, so
// daemons of this build must not count it as theirs.
const WORKER_LOCK: &str = "worker-v2.lock";
const LEGACY_WORKER_LOCK: &str = "worker.lock";

#[derive(Debug)]
struct HistoryLock(File);

impl std::ops::Deref for HistoryLock {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}

impl Drop for HistoryLock {
    fn drop(&mut self) {
        // Forked subprocesses can retain the open-file description before exec.
        // Explicit unlock releases ownership without waiting for those copies.
        let _ = self.0.unlock();
    }
}

/// Selects an isolated history directory, keyed by canonical Git common directory.
pub fn resolve_cache(
    root: &Path,
    live_override: Option<&Path>,
    history_override: Option<&Path>,
) -> Result<PathBuf> {
    let repository = GitRepository::discover(root)?;
    let base = if let Some(path) = history_override {
        path.to_owned()
    } else if let Some(path) = live_override {
        path.join("history")
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
            .with_coded_context(|| {
                coded!(
                    HistoryCacheUnavailable,
                    "set --history-cache or XDG_CACHE_HOME"
                )
            })?
            .join("trufflepig")
            .join("history")
    };
    Ok(base.join(
        blake3::hash(repository.common_dir.as_os_str().as_bytes())
            .to_hex()
            .as_str(),
    ))
}

/// Creates `path` for its owner only. An idle daemon repeats this, so it writes
/// nothing when the directory is already private.
fn private_directory(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    if fs::metadata(path)?.permissions().mode() & 0o777 != 0o700 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn open_lock(path: &Path) -> Result<HistoryLock> {
    Ok(HistoryLock(
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?,
    ))
}

fn worker_lock(cache: &Path) -> Result<HistoryLock> {
    private_directory(cache)?;
    open_lock(&cache.join(WORKER_LOCK))
}

/// Holds the worker leases of this and older builds.
pub(crate) struct ExcludedWorkers {
    _leases: [HistoryLock; 2],
}

/// Keeps every worker out of `cache`, or `None` without waiting while one runs.
pub(crate) fn try_exclude_workers(cache: &Path) -> Result<Option<ExcludedWorkers>> {
    let leases = [
        open_lock(&cache.join(WORKER_LOCK))?,
        open_lock(&cache.join(LEGACY_WORKER_LOCK))?,
    ];
    for lease in &leases {
        match lease.try_lock().map_err(std::io::Error::from) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error).context("exclude history workers"),
        }
    }
    Ok(Some(ExcludedWorkers { _leases: leases }))
}

fn registration_lock(cache: &Path) -> Result<HistoryLock> {
    let lock = open_lock(&cache.join("registrations.lock"))?;
    lock.lock()?;
    Ok(lock)
}

/// Reports advisory worker ownership without scheduling or creating a worker.
pub fn is_running(cache: &Path) -> Result<bool> {
    let lock = match OpenOptions::new()
        .read(true)
        .write(true)
        .open(cache.join(WORKER_LOCK))
    {
        Ok(lock) => HistoryLock(lock),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("inspect history worker lock"),
    };
    match lock.try_lock().map_err(std::io::Error::from) {
        Ok(()) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(true),
        Err(error) => Err(error).context("inspect history worker ownership"),
    }
}

/// Registers a daemon and starts a detached worker when no worker owns the pair.
/// The worker serves the root while the lease, or another one for it, is held.
pub fn start(root: &Path, cache: &Path) -> Result<RegistrationLease> {
    let lease = RegistrationLease::acquire(root, cache)?;
    ensure_worker(root, cache)?;
    Ok(lease)
}

fn ensure_worker(root: &Path, cache: &Path) -> Result<()> {
    if is_running(cache)? {
        return Ok(());
    }
    let canonical_cache = cache.canonicalize()?;
    let executable = current_background_executable(&canonical_cache, BackgroundOwner::RootDaemon)?;
    spawn_worker(&executable, root, &canonical_cache)?;
    Ok(())
}

fn spawn_worker(executable: &Path, root: &Path, cache: &Path) -> Result<BackgroundChild> {
    let mut command = Command::new(executable);
    command
        .arg("--root")
        .arg(root)
        .arg("--history-cache")
        .arg(cache)
        .arg("history-serve");
    Ok(spawn_background_for(
        &mut command,
        executable,
        "history worker",
        cache,
    )?)
}

/// Indexes the tips of registered worktrees; SQLite checkpoints survive termination.
/// A worker whose tips are complete only reads, until a tip moves or a view is due
/// for its daily renewal.
pub fn serve(cache: &Path) -> Result<()> {
    let lock = worker_lock(cache)?;
    match lock.try_lock().map_err(std::io::Error::from) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
        Err(error) => return Err(error).context("acquire history worker lock"),
    }
    // Git ingestion is background work; interactive daemons keep priority.
    tp_runtime::background_priority::lower_current_thread();
    let mut watch = tip_watch::TipWatch::new(cache);
    loop {
        let roots = active_roots(cache)?;
        if roots.is_empty() {
            return Ok(());
        }
        watch.follow(&roots);
        if !watch.advance() {
            watch.wait();
        }
    }
}
