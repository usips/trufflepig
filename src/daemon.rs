//! Per-root, coordinator, and router Unix daemons: concurrent request workers
//! beside one maintenance thread that reconciles filesystem updates.
//! Clients reach them through `tp_runtime::daemon_transport`.

mod reconciler;
mod server;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail};
use fs2::FileExt;
use server::AdmissionTier;
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tp_runtime::daemon_transport::{
    RUNNING_PROBE_WAIT, SOCKET_NAME, socket_connect, startup_index_owner_running_by,
};
use tp_runtime::query_deadline::QueryDeadline;

pub use server::{AcceptedRequest, DaemonHandler};

const STARTUP_LOCK_HANDOFF_WAIT: Duration = Duration::from_secs(1);
const STARTUP_LOCK_POLL: Duration = Duration::from_millis(10);
/// Default idle lifetime for a per-root index daemon before it exits cleanly.
/// The next query respawns it against the already-published SQLite cache.
const DEFAULT_ROOT_IDLE_SECS: u64 = 15 * 60;
/// Default idle lifetime for a workspace coordinator before it exits cleanly.
const DEFAULT_COORDINATOR_IDLE_SECS: u64 = 30 * 60;

fn configured_idle_timeout(var: &str, default_secs: u64) -> Option<Duration> {
    let secs = std::env::var(var)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(default_secs);
    (secs > 0).then(|| Duration::from_secs(secs))
}

/// Serves a per-root index daemon: watches `root`, reconciles on the
/// maintenance thread, and answers requests concurrently from the first moment.
/// Returns once the root is gone, after sustained idleness, on `stop`, or on
/// a failed initial reconcile.
pub fn serve(root: &Path, cache: &Path, handler: impl DaemonHandler) -> Result<()> {
    let profile = server::ServeProfile {
        name: "root",
        watching: true,
        pool: tp_runtime::request_pool::ROOT_POOL,
        tier: AdmissionTier::Root,
        spool: None,
        idle_timeout: configured_idle_timeout("TRUFFLEPIG_ROOT_IDLE_SECS", DEFAULT_ROOT_IDLE_SECS),
    };
    server::serve(root, cache, &profile, handler)
}

/// Serves a workspace coordinator without watching or indexing a root.
pub fn serve_coordinator(root: &Path, cache: &Path, handler: impl DaemonHandler) -> Result<()> {
    let profile = server::ServeProfile {
        name: "coordinator",
        watching: false,
        pool: tp_runtime::request_pool::COORDINATOR_POOL,
        tier: AdmissionTier::Coordinator,
        spool: None,
        idle_timeout: configured_idle_timeout(
            "TRUFFLEPIG_COORDINATOR_IDLE_SECS",
            DEFAULT_COORDINATOR_IDLE_SECS,
        ),
    };
    server::serve(root, cache, &profile, handler)
}

/// Serves the per-user router on `dir`'s socket and the `spool` directory.
pub fn serve_router(dir: &Path, spool: &Path, handler: impl DaemonHandler) -> Result<()> {
    let profile = server::ServeProfile {
        name: "router",
        watching: false,
        pool: tp_runtime::request_pool::ROUTER_POOL,
        tier: AdmissionTier::Router,
        spool: Some(spool),
        idle_timeout: None,
    };
    server::serve(Path::new("/"), dir, &profile, handler)
}

struct DaemonSocket {
    listener: UnixListener,
    path: PathBuf,
    inode: u64,
    _lock: File,
}

impl DaemonSocket {
    fn bind(cache: &Path, tier: AdmissionTier) -> Result<Self> {
        fs::create_dir_all(cache).context("create daemon cache directory")?;
        fs::set_permissions(cache, fs::Permissions::from_mode(0o700))?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(cache.join("daemon.lock"))?;
        let path = cache.join(SOCKET_NAME);
        lock_unowned_socket(&lock, cache, &path, tier)
            .context("a daemon already owns this repository")?;
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                match socket_connect::connect_by(&path, &QueryDeadline::after(RUNNING_PROBE_WAIT)) {
                    Ok(_) => bail!("a listener already owns the repository socket"),
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::NotFound | ErrorKind::ConnectionRefused
                        ) => {}
                    Err(error) => return Err(error).context("inspect existing repository socket"),
                }
                fs::remove_file(&path)?;
            }
            Ok(_) => bail!("refusing to remove non-socket at {}", path.display()),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let listener = UnixListener::bind(&path).context("bind repository daemon socket")?;
        let socket = Self {
            listener,
            inode: fs::symlink_metadata(&path)?.ino(),
            path,
            _lock: lock,
        };
        fs::set_permissions(&socket.path, fs::Permissions::from_mode(0o600))?;
        socket.listener.set_nonblocking(true)?;
        Ok(socket)
    }
}

fn lock_unowned_socket(
    lock: &File,
    cache: &Path,
    socket: &Path,
    tier: AdmissionTier,
) -> Result<()> {
    let startup = QueryDeadline::after(STARTUP_LOCK_HANDOFF_WAIT);
    let mut retirement = None;
    loop {
        let deadline = retirement.as_ref().unwrap_or(&startup);
        let error = match lock.try_lock_exclusive() {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::WouldBlock && !deadline.expired() => error,
            Err(error) => return Err(error.into()),
        };
        let may_take_over = match fs::symlink_metadata(socket) {
            // Starting or stopping owners can hold the lock with no socket.
            Err(error) if error.kind() == ErrorKind::NotFound => true,
            Ok(metadata)
                if metadata.file_type().is_socket()
                    && matches!(tier, AdmissionTier::Root | AdmissionTier::Coordinator) =>
            {
                // A stale owner can bind after the client's initial connection attempt.
                let handoff = retirement.get_or_insert_with(|| {
                    QueryDeadline::after(server::LISTENER_DRAIN_WAIT + STARTUP_LOCK_HANDOFF_WAIT)
                });
                !startup_index_owner_running_by(cache, handoff)?
            }
            _ => false,
        };
        if !may_take_over {
            return Err(error.into());
        }
        std::thread::sleep(
            retirement
                .as_ref()
                .unwrap_or(&startup)
                .cap(STARTUP_LOCK_POLL),
        );
    }
}

impl Drop for DaemonSocket {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|metadata| metadata.file_type().is_socket() && metadata.ino() == self.inode)
        {
            let _ = fs::remove_file(&self.path);
        }
        let _ = FileExt::unlock(&self._lock);
    }
}
