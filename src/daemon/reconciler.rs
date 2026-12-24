//! The maintenance thread: watches non-pruned dirs, schedules reconciliation,
//! detects a vanished root or sustained idleness, drains the spool, and runs idle work.
use super::server::{DaemonHandler, RequestAdmission, ServerState};
use notify::{EventKind, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use tp_runtime::daemon_transport::spool::SpoolServer;

/// Periodic recovery reconcile without a watcher (polling mode).
pub(super) const RECONCILE_INTERVAL: Duration = Duration::from_secs(30);
/// Periodic recovery reconcile while a watcher delivers change hints. Walking a
/// large unchanged tree every 30 s kept idle daemons at a fifth of a core each.
pub(super) const WATCHED_RECONCILE_INTERVAL: Duration = Duration::from_secs(300);
/// Build, VCS, and worktree directories the index walk prunes; their churn is
/// never an indexed change and must never receive inotify watches.
const UNINDEXED_DIRECTORIES: [&str; 5] = [
    ".git",
    "target",
    "node_modules",
    ".trufflepig",
    ".worktrees",
];
/// Upper bound on per-daemon inotify directory watches before falling back to
/// periodic polling, preventing watch-table and heap bloat on massive trees.
pub(super) const MAX_WATCHED_DIRS: usize = 4_096;
const CREATED_DIR_QUEUE: usize = 256;
pub(super) const DEBOUNCE: Duration = Duration::from_millis(75);
pub(super) const MAX_DEBOUNCE: Duration = Duration::from_secs(1);
/// The pause after a pass, as a multiple of its duration, before watch events
/// start another: maintenance under steady edits uses about a quarter of a thread.
const PACING_FACTOR: u32 = 3;
/// Longest pause between passes, so freshness wins once passes are slow.
pub(super) const MAX_PACING: Duration = Duration::from_secs(10);
/// Longest sleep while a paced change waits, so a republish request is seen soon.
const PACED_WAIT: Duration = Duration::from_millis(100);
/// Pause between maintenance ticks while a change waits out its debounce, or
/// while the spool cannot be watched.
const MAINTENANCE_TICK: Duration = Duration::from_millis(20);
/// Longest maintenance wait of a watched root without pending changes.
const WATCHED_IDLE_WAIT: Duration = Duration::from_millis(100);
/// Longest maintenance wait of a router or coordinator. Its periodic work is due
/// once a second at most, and spooled requests and stops end the wait early.
const IDLE_WAIT: Duration = Duration::from_secs(1);

pub(super) struct ReconcileSchedule {
    interval: Duration,
    last_reconcile: Instant,
    first_event: Option<Instant>,
    latest_event: Option<Instant>,
    /// Watch events wait until this instant; a republish request does not.
    paced_until: Instant,
}

impl ReconcileSchedule {
    pub(super) fn new(now: Instant, interval: Duration) -> Self {
        Self {
            interval,
            last_reconcile: now,
            first_event: None,
            latest_event: None,
            paced_until: now,
        }
    }

    pub(super) fn due(&mut self, now: Instant, changed: bool) -> bool {
        if changed {
            self.first_event.get_or_insert(now);
            self.latest_event = Some(now);
        }
        if now.duration_since(self.last_reconcile) >= self.interval {
            return true;
        }
        let settled = |event: Option<Instant>, wait| {
            event.is_some_and(|time| now.duration_since(time) >= wait)
        };
        now >= self.paced_until
            && (settled(self.latest_event, DEBOUNCE) || settled(self.first_event, MAX_DEBOUNCE))
    }

    /// How long to sleep while a change waits for its debounce or for pacing;
    /// `None` when no change is pending.
    pub(super) fn pending_wait(&self, now: Instant) -> Option<Duration> {
        self.first_event?;
        let paced = self.paced_until.saturating_duration_since(now);
        Some(paced.clamp(MAINTENANCE_TICK, PACED_WAIT))
    }

    /// Lifts pacing for a reader waiting on a republish, which also proves the
    /// index is behind the tree when no watcher said so.
    pub(super) fn republish_requested(&mut self, now: Instant) {
        self.paced_until = now;
        self.first_event.get_or_insert(now);
        self.latest_event.get_or_insert(now);
    }

    pub(super) fn completed(&mut self, now: Instant, pass: Duration) {
        self.last_reconcile = now;
        self.paced_until = now + pass.saturating_mul(PACING_FACTOR).min(MAX_PACING);
        self.first_event = None;
        self.latest_event = None;
    }
}

/// Whether a watched path may affect the index: outside pruned build/VCS trees.
pub(super) fn indexed_path(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).map_or(true, |relative| {
        !relative.components().any(|part| {
            UNINDEXED_DIRECTORIES
                .iter()
                .any(|name| part.as_os_str() == *name)
        })
    })
}

/// Collects non-pruned directories under `start` up to `limit`, skipping
/// symlinks, `cache`, `UNINDEXED_DIRECTORIES`, and nested Git repositories.
/// Returns `None` when the tree exceeds `limit` so the caller falls back to polling.
pub(super) fn collect_watch_dirs(
    root: &Path,
    start: &Path,
    cache: &Path,
    limit: usize,
) -> Option<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    let mut stack = vec![start.to_owned()];
    while let Some(dir) = stack.pop() {
        if dirs.len() >= limit {
            return None;
        }
        dirs.push(dir.clone());
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            if path.starts_with(cache) || !indexed_path(root, &path) {
                continue;
            }
            if path != root && path.join(".git").exists() {
                continue;
            }
            stack.push(path);
        }
    }
    Some(dirs)
}

struct PrunedWatcher {
    watcher: notify::RecommendedWatcher,
    created: mpsc::Receiver<PathBuf>,
    watched: HashSet<PathBuf>,
    root: PathBuf,
    cache: PathBuf,
    limit: usize,
}

impl PrunedWatcher {
    #[expect(
        clippy::print_stderr,
        reason = "daemon filesystem watcher diagnostics on stderr"
    )]
    fn open(
        root: &Path,
        cache: &Path,
        dirty: Arc<AtomicBool>,
        state: Arc<ServerState>,
    ) -> Option<Self> {
        let Some(dirs) = collect_watch_dirs(root, root, cache, MAX_WATCHED_DIRS) else {
            eprintln!(
                "trufflepig: {} exceeds {MAX_WATCHED_DIRS} watched directories; using periodic reconciliation",
                root.display()
            );
            return None;
        };
        let (created_tx, created_rx) = mpsc::sync_channel::<PathBuf>(CREATED_DIR_QUEUE);
        let cache_cb = cache.to_owned();
        let root_cb = root.to_owned();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let changed = match event {
                Ok(event) => {
                    if event.need_rescan() {
                        eprintln!("trufflepig: watcher lost events; scheduling reconciliation");
                    }
                    if matches!(event.kind, EventKind::Create(_)) {
                        for path in &event.paths {
                            if !path.starts_with(&cache_cb) && indexed_path(&root_cb, path) {
                                let _ = created_tx.try_send(path.clone());
                            }
                        }
                    }
                    event.need_rescan()
                        || (!matches!(event.kind, EventKind::Access(_))
                            && (event.paths.is_empty()
                                || event.paths.iter().any(|path| {
                                    !path.starts_with(&cache_cb) && indexed_path(&root_cb, path)
                                })))
                }
                Err(error) => {
                    eprintln!("trufflepig: watcher failed; scheduling reconciliation: {error}");
                    true
                }
            };
            if changed {
                dirty.store(true, Ordering::Release);
                state.wake.wake_maintenance();
            }
        });
        let mut watcher = match watcher {
            Ok(watcher) => watcher,
            Err(error) => {
                eprintln!(
                    "trufflepig: watcher unavailable; using periodic reconciliation: {error}"
                );
                return None;
            }
        };
        let mut watched = HashSet::with_capacity(dirs.len());
        for dir in dirs {
            if let Err(error) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
                eprintln!(
                    "trufflepig: watcher unavailable; using periodic reconciliation: {error}"
                );
                return None;
            }
            watched.insert(dir);
        }
        Some(Self {
            watcher,
            created: created_rx,
            watched,
            root: root.to_owned(),
            cache: cache.to_owned(),
            limit: MAX_WATCHED_DIRS,
        })
    }

    /// Watches newly created non-pruned directories; returns `false` if the
    /// watch budget is exceeded and the caller should fall back to polling.
    fn register_created(&mut self) -> bool {
        while let Ok(path) = self.created.try_recv() {
            if self.watched.contains(&path) || path.starts_with(&self.cache) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() || !indexed_path(&self.root, &path) {
                continue;
            }
            if path != self.root && path.join(".git").exists() {
                continue;
            }
            let remaining = self.limit.saturating_sub(self.watched.len());
            let Some(dirs) = collect_watch_dirs(&self.root, &path, &self.cache, remaining) else {
                return false;
            };
            for dir in dirs {
                if self.watched.contains(&dir) {
                    continue;
                }
                if self
                    .watcher
                    .watch(&dir, RecursiveMode::NonRecursive)
                    .is_ok()
                {
                    self.watched.insert(dir);
                }
            }
        }
        true
    }
}

/// Wakes maintenance when a client drops a request into the spool.
fn watch_spool(dir: &Path, state: Arc<ServerState>) -> Option<notify::RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        // Claims, replies, and the heartbeat also touch the directory.
        let arrived = event.is_ok_and(|event| {
            event.need_rescan()
                || !matches!(event.kind, EventKind::Access(_) | EventKind::Remove(_))
                    && event
                        .paths
                        .iter()
                        .any(|path| path.extension().is_some_and(|kind| kind == "request"))
        });
        if arrived {
            state.wake.wake_maintenance();
        }
    })
    .ok()?;
    watcher.watch(dir, RecursiveMode::NonRecursive).ok()?;
    Some(watcher)
}

/// What the maintenance thread owns besides the handler.
pub(super) struct Maintenance {
    pub root: PathBuf,
    pub cache: PathBuf,
    pub watching: bool,
    pub spool: Option<SpoolServer>,
    pub spool_dir: Option<PathBuf>,
    pub idle_timeout: Option<Duration>,
}

impl Maintenance {
    /// Watches the root, if this daemon has one; `None` means periodic polling.
    fn open_watcher(
        &self,
        dirty: &Arc<AtomicBool>,
        state: &Arc<ServerState>,
    ) -> Option<PrunedWatcher> {
        if !self.watching {
            return None;
        }
        let (dirty, state) = (Arc::clone(dirty), Arc::clone(state));
        PrunedWatcher::open(&self.root, &self.cache, dirty, state)
    }

    /// How long a quiet maintenance thread may block between ticks.
    fn idle_wait(&self, spool_watched: bool) -> Duration {
        if self.spool.is_some() && !spool_watched {
            MAINTENANCE_TICK
        } else if self.watching {
            WATCHED_IDLE_WAIT
        } else {
            IDLE_WAIT
        }
    }
}

/// Runs until the server stops. A failed initial reconcile, a vanished root, or
/// sustained idleness stops the server; later reconcile failures keep periodic retry active.
#[expect(
    clippy::print_stderr,
    reason = "daemon maintenance lifecycle diagnostics on stderr"
)]
pub(super) fn run<H: DaemonHandler>(
    mut maintenance: Maintenance,
    handler: &Arc<H>,
    admission: &Arc<RequestAdmission>,
    state: &Arc<ServerState>,
) {
    let dirty = Arc::new(AtomicBool::new(false));
    let mut watcher = maintenance.open_watcher(&dirty, state);
    // The initial scan runs at normal priority: it is what a fresh root's first
    // queries wait for. Later reconciles yield to interactive work.
    if !wait_to_reconcile(&maintenance, handler, state) {
        return;
    }
    let Some(initial) = survive(state, || handler.reconcile()) else {
        return;
    };
    if let Err(error) = initial {
        state.fail(error.context("initial repository reconciliation"));
        return;
    }
    trim_allocator();
    state.touch();
    if maintenance.watching {
        tp_runtime::background_priority::lower_current_thread();
    }
    let interval = if watcher.is_some() {
        WATCHED_RECONCILE_INTERVAL
    } else {
        RECONCILE_INTERVAL
    };
    let mut schedule = ReconcileSchedule::new(Instant::now(), interval);
    let spool_watcher = maintenance
        .spool_dir
        .as_deref()
        .and_then(|dir| watch_spool(dir, Arc::clone(state)));
    let idle_wait = maintenance.idle_wait(spool_watcher.is_some());
    while !state.stopping() {
        if let Some(active_watcher) = &mut watcher
            && !active_watcher.register_created()
        {
            watcher = None;
            schedule.interval = RECONCILE_INTERVAL;
        }
        if tp_index::store::take_republish_request(&maintenance.cache) {
            schedule.republish_requested(Instant::now());
        }
        // A refused pass stays due, so asking again needs no new event.
        let due = schedule.due(Instant::now(), dirty.swap(false, Ordering::AcqRel));
        let Some(start) = survive(state, || due && handler.may_reconcile()) else {
            return;
        };
        if start {
            if maintenance.watching && !maintenance.root.is_dir() {
                eprintln!(
                    "trufflepig: root {} is gone; daemon exiting",
                    maintenance.root.display()
                );
                state.stop();
                return;
            }
            let started = Instant::now();
            let Some(reconciled) = survive(state, || handler.reconcile()) else {
                return;
            };
            if let Err(error) = reconciled {
                eprintln!(
                    "trufflepig: reconciliation failed; periodic retry remains active: {error:#}"
                );
            }
            trim_allocator();
            schedule.completed(Instant::now(), started.elapsed());
        }
        if let Some(spool) = &mut maintenance.spool {
            super::server::dispatch_spooled(spool, handler, admission, state);
        }
        if survive(state, || handler.idle()).is_none() {
            return;
        }
        match survive(state, || handler.requested_exit()) {
            None => return,
            Some(Some(exit)) => {
                state.fail(exit);
                return;
            }
            Some(None) => {}
        }
        if exits_when_idle(&maintenance, handler, admission, state) {
            return;
        }
        rest(&schedule, state, idle_wait);
    }
}

/// Blocks until the next tick is worth running. While a change is pending only a
/// stop ends the pause early: an event storm must not turn the debounce into a spin.
fn rest(schedule: &ReconcileSchedule, state: &ServerState, idle_wait: Duration) {
    match schedule.pending_wait(Instant::now()) {
        Some(wait) => state.wait_unless_stopped(wait),
        None => state.wake.wait_maintenance(idle_wait),
    }
}

/// Stops a server that has been idle for its whole timeout.
#[expect(clippy::print_stderr, reason = "daemon exit diagnostic on stderr")]
fn exits_when_idle<H: DaemonHandler>(
    maintenance: &Maintenance,
    handler: &Arc<H>,
    admission: &RequestAdmission,
    state: &ServerState,
) -> bool {
    let Some(limit) = maintenance.idle_timeout.filter(|limit| {
        state.idle_elapsed() >= *limit
            && state.pending_frames() == 0
            && admission.is_idle()
            && handler.can_idle_exit()
    }) else {
        return false;
    };
    eprintln!(
        "trufflepig: root {} idle for {}s; daemon exiting",
        maintenance.root.display(),
        limit.as_secs()
    );
    state.stop();
    true
}

/// Waits until the handler may run its first reconcile; false when the server
/// stops or a watched root disappears first.
fn wait_to_reconcile<H: DaemonHandler>(
    maintenance: &Maintenance,
    handler: &Arc<H>,
    state: &ServerState,
) -> bool {
    while !state.stopping() {
        if maintenance.watching && !maintenance.root.is_dir() {
            state.stop();
            return false;
        }
        match survive(state, || handler.may_reconcile()) {
            None => return false,
            Some(true) => return true,
            Some(false) => state.wait_unless_stopped(PACED_WAIT),
        }
    }
    false
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[expect(
    unsafe_code,
    reason = "glibc malloc_trim(0) hint after repository reconciliation"
)]
fn trim_allocator() {
    // SAFETY: malloc_trim(0) is a thread-safe glibc hint with no pointer arguments.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_allocator() {}

/// Runs maintenance work; a panic stops the server with an `internal_error`
/// (the next client starts a fresh daemon) instead of leaving it unmaintained.
fn survive<T>(state: &ServerState, work: impl FnOnce() -> T) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(value) => Some(value),
        Err(panic) => {
            state.fail(anyhow::anyhow!(coded!(
                InternalError,
                "daemon maintenance panicked: {}",
                super::server::panic_message(panic.as_ref())
            )));
            None
        }
    }
}
