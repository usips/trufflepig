//! Background semantic preparation for one committed source generation.
//!
//! Preparation reads immutable region text in small snapshots, then releases
//! the index read transaction before serialized inference. Progress and
//! outcomes survive process restarts and are keyed by content, never region IDs.

mod preparation_cache;
mod preparation_snapshot;
mod preparation_worker;

#[cfg(feature = "semantic")]
pub(crate) use preparation_cache::LEASE_FILE;
pub use preparation_cache::request_from_search;
#[doc(hidden)]
pub use preparation_worker::ClosureWorker;
pub use preparation_worker::{EmbeddingWorker, ForegroundWorker, SharedWorker};

use crate::index_error::{IndexContext, IndexError, Result};
use preparation_snapshot::{
    current_counts, open_index, read_generation, read_published_generation, snapshot_content_keys,
    snapshot_size, snapshot_units,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const SNAPSHOT_WINDOW: usize = 256;
pub const MAX_BATCH: usize = 8;
pub const MAX_MODEL_TOKENS: usize = 4_096;
/// Maximum padded token count for one preparation batch.
pub const MAX_PADDED_TOKENS: usize = 8_192;
const RETRY_WINDOW: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreparationState {
    Idle,
    Running,
    Completed,
    Superseded,
    Failed,
    Capacity,
}

impl PreparationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Superseded => "superseded",
            Self::Failed => "failed",
            Self::Capacity => "capacity",
        }
    }

    fn terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Superseded | Self::Failed | Self::Capacity
        )
    }
}

impl std::str::FromStr for PreparationState {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "idle" => Ok(Self::Idle),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "superseded" => Ok(Self::Superseded),
            "failed" => Ok(Self::Failed),
            "capacity" => Ok(Self::Capacity),
            _ => Err(format!("unknown preparation state {value:?}")),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PreparationStatus {
    pub generation: i64,
    pub state: PreparationState,
    pub cursor: usize,
    pub total: usize,
    pub cached: usize,
    pub missing: usize,
    pub failures: usize,
    pub error: Option<String>,
}

impl PreparationStatus {
    /// The state of a root without a published generation.
    fn unpublished() -> Self {
        Self {
            generation: 0,
            state: PreparationState::Idle,
            cursor: 0,
            total: 0,
            cached: 0,
            missing: 0,
            failures: 0,
            error: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ScheduleReceipt {
    /// `None` when the request waits for the first published index.
    pub captured_generation: Option<i64>,
    pub coalesced: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PreparationWait {
    pub captured_generation: i64,
    pub state: PreparationState,
    pub status: PreparationStatus,
}

impl PreparationWait {
    pub fn is_terminal(&self) -> bool {
        self.state.terminal()
    }
}

/// One published generation and the index epoch that numbers it; a recreated
/// index restarts generations under a new epoch.
#[derive(Clone, Debug, Eq, PartialEq)]
struct PublishedGeneration {
    index_epoch: String,
    generation: i64,
}

/// Text and its immutable cache identity; no index row identity crosses the worker boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmbeddingInput {
    pub content_key: String,
    pub text: String,
    pub token_count: usize,
}

/// Requests preparation in the persistent per-root worker, if one is running.
pub fn schedule(root: &Path, cache: &Path) -> Result<ScheduleReceipt> {
    request_schedule(root, cache)
}

/// Explicitly retries a terminal current-generation preparation run.
pub fn retry(root: &Path, cache: &Path) -> Result<ScheduleReceipt> {
    request_schedule_with_reset(root, cache)
}

/// Whether a root that requested preparation still needs a sweep of its published
/// generation; a root that never requested it stays without preparation state.
pub fn has_pending_request(root: &Path, cache: &Path) -> Result<bool> {
    if !preparation_cache::PreparationCache::exists(cache) {
        return preparation_cache::search_requested(root, cache);
    }
    let store = crate::store::Store::open(root, cache)?;
    preparation_cache::has_pending_sweep(root, cache, &read_published_generation(&store.conn)?)
}

/// The generation preparation would take now; `None` before the first publication.
pub fn published_generation(root: &Path, cache: &Path) -> Result<Option<i64>> {
    open_index(root, cache)?
        .map(|index| read_generation(&index))
        .transpose()
}

/// Returns current-generation counts from the index and verified embedding cache.
pub fn status(root: &Path, cache: &Path) -> Result<PreparationStatus> {
    let Some(mut index) = open_index(root, cache)? else {
        return Ok(PreparationStatus {
            error: Some("index_warming: initial index is not published".into()),
            ..PreparationStatus::unpublished()
        });
    };
    let mut preparation = preparation_cache::PreparationCache::open(root, cache)?;
    current_status(&mut index, &mut preparation)
}

/// Bounded variant used by clients that have their own request deadline.
pub fn wait_timeout(
    root: &Path,
    cache: &Path,
    captured_generation: i64,
    timeout: Duration,
) -> Result<PreparationWait> {
    if captured_generation <= 0 {
        return Err(coded!(PreparationUnavailable, "invalid captured source generation").into());
    }
    let started = Instant::now();
    loop {
        let Some(index) = open_index(root, cache)? else {
            return Err(no_published_generation());
        };
        let current_generation = read_generation(&index)?;
        let preparation = preparation_cache::PreparationCache::open(root, cache)?;
        if current_generation > captured_generation {
            let status = superseded_status(captured_generation, &preparation);
            return Ok(PreparationWait {
                captured_generation,
                state: PreparationState::Superseded,
                status,
            });
        }
        if let Some(run) = preparation.run(captured_generation)?
            && run.state.terminal()
        {
            return Ok(wait_from_run(captured_generation, run));
        }
        if current_generation < captured_generation {
            return Err(coded!(
                PreparationUnavailable,
                "captured generation {captured_generation} is ahead of index generation {current_generation}"
            )
            .into());
        }
        if started.elapsed() >= timeout {
            return Ok(timeout_wait(captured_generation));
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// Runs exactly one current-generation sweep synchronously.
pub fn run_foreground<W: EmbeddingWorker>(
    root: &Path,
    cache: &Path,
    mut worker: W,
) -> Result<PreparationStatus> {
    let Some(mut index) = open_index(root, cache)? else {
        return Err(no_published_generation());
    };
    let published = read_published_generation(&index)?;
    let Some(_lease) = preparation_cache::PreparationLease::try_acquire(cache)? else {
        return Err(coded!(
            PreparationBusy,
            "another process owns the preparation sweep"
        )
        .into());
    };
    prepare_store(root, cache)?;
    let mut preparation = preparation_cache::PreparationCache::open(root, cache)?;
    preparation.bind_epoch(&published)?;
    let _ = prepare_generation(
        &mut index,
        &mut preparation,
        &mut worker,
        published.generation,
        true,
    )?;
    current_status(&mut index, &mut preparation)
}

enum Command {
    Schedule {
        root: PathBuf,
        cache: PathBuf,
        reset_terminal: bool,
    },
    Stop,
}

struct Wake {
    epoch: Mutex<u64>,
    changed: Condvar,
}

enum WorkerSlot {
    Lazy(Option<Box<dyn EmbeddingWorker>>),
    Running {
        commands: mpsc::SyncSender<Command>,
        thread: Option<JoinHandle<()>>,
    },
    Stopped,
}

/// Owns one lazily spawned preparation thread and its separate SQLite handle.
pub struct PreparationManager {
    slot: Mutex<WorkerSlot>,
    wake: Arc<Wake>,
    active: Arc<AtomicBool>,
}

impl PreparationManager {
    pub fn new<W: EmbeddingWorker + 'static>(worker: W) -> Self {
        let wake = Arc::new(Wake {
            epoch: Mutex::new(0),
            changed: Condvar::new(),
        });
        Self {
            slot: Mutex::new(WorkerSlot::Lazy(Some(Box::new(worker)))),
            wake,
            active: Arc::new(AtomicBool::new(false)),
        }
    }

    /// True while a background preparation sweep is actively running.
    pub fn is_busy(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    fn send_command(&self, command: Command) -> Result<()> {
        let mut slot = self
            .slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let WorkerSlot::Lazy(worker) = &mut *slot {
            let Some(worker) = worker.take() else {
                return Err(IndexError::msg("preparation worker is stopped"));
            };
            let (sender, receiver) = mpsc::sync_channel(1);
            let worker_wake = Arc::clone(&self.wake);
            let worker_active = Arc::clone(&self.active);
            let thread = thread::Builder::new()
                .name("trufflepig-semantic-preparation".into())
                .spawn(move || worker_loop(&receiver, worker, &worker_wake, &worker_active))
                .context("start semantic preparation thread")?;
            *slot = WorkerSlot::Running {
                commands: sender,
                thread: Some(thread),
            };
        }
        let WorkerSlot::Running { commands, .. } = &*slot else {
            return Err(IndexError::msg("preparation worker is stopped"));
        };
        match commands.try_send(command) {
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => Ok(()),
            Err(mpsc::TrySendError::Disconnected(_)) => {
                Err(IndexError::msg("preparation worker is stopped"))
            }
        }
    }

    /// Schedules the current source generation and wakes the persistent worker.
    pub fn schedule(&self, root: &Path, cache: &Path) -> Result<ScheduleReceipt> {
        let receipt = request_schedule(root, cache)?;
        self.send_command(Command::Schedule {
            root: root.to_owned(),
            cache: cache.to_owned(),
            reset_terminal: false,
        })?;
        self.notify();
        Ok(receipt)
    }

    /// Schedules the current generation and reopens a terminal run.
    pub fn retry(&self, root: &Path, cache: &Path) -> Result<ScheduleReceipt> {
        let receipt = request_schedule_with_reset(root, cache)?;
        self.send_command(Command::Schedule {
            root: root.to_owned(),
            cache: cache.to_owned(),
            reset_terminal: false,
        })?;
        self.notify();
        Ok(receipt)
    }

    #[cfg(test)]
    pub fn wait_timeout(
        &self,
        root: &Path,
        cache: &Path,
        captured_generation: i64,
        timeout: Duration,
    ) -> Result<PreparationWait> {
        // A manager-owned worker may not have reached its first command yet;
        // polling also observes progress made by another process holding lease.
        wait_timeout(root, cache, captured_generation, timeout)
    }

    #[cfg(test)]
    fn stop_and_join(&mut self) {
        let slot = self
            .slot
            .get_mut()
            .unwrap_or_else(|poison| poison.into_inner());
        if let WorkerSlot::Running { commands, thread } = slot {
            assert!(commands.send(Command::Stop).is_ok());
            thread.take().unwrap().join().unwrap();
        }
        *slot = WorkerSlot::Stopped;
    }

    fn notify(&self) {
        if let Ok(mut epoch) = self.wake.epoch.lock() {
            *epoch = epoch.wrapping_add(1);
            self.wake.changed.notify_all();
        }
    }
}

impl Drop for PreparationManager {
    fn drop(&mut self) {
        let slot = self
            .slot
            .get_mut()
            .unwrap_or_else(|poison| poison.into_inner());
        if let WorkerSlot::Running { commands, thread } = slot {
            let _ = commands.try_send(Command::Stop);
            // Providers cannot be force-cancelled by this owner. Dropping the
            // handle keeps daemon shutdown bounded; the worker exits at a command
            // boundary after its provider deadline.
            let _ = thread.take();
        }
        *slot = WorkerSlot::Stopped;
        self.notify();
    }
}

struct ActiveGuard(Arc<AtomicBool>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct WorkerContext {
    root: PathBuf,
    cache: PathBuf,
    _lease: preparation_cache::PreparationLease,
    index: Connection,
    preparation: preparation_cache::PreparationCache,
}

fn worker_loop(
    receiver: &mpsc::Receiver<Command>,
    mut worker: Box<dyn EmbeddingWorker>,
    wake: &Wake,
    active: &Arc<AtomicBool>,
) {
    // Background preparation yields to the daemon's request workers.
    tp_runtime::background_priority::lower_current_thread();
    let mut context: Option<WorkerContext> = None;
    while let Ok(command) = receiver.recv() {
        match command {
            Command::Stop => return,
            Command::Schedule {
                root,
                cache,
                reset_terminal,
            } => {
                active.store(true, Ordering::Release);
                let _busy = ActiveGuard(Arc::clone(active));
                let same_context = context
                    .as_ref()
                    .is_some_and(|context| context.root == root && context.cache == cache);
                if !same_context {
                    context = match preparation_cache::PreparationLease::try_acquire(&cache) {
                        Ok(Some(lease)) => {
                            match (
                                open_index(&root, &cache),
                                preparation_cache::PreparationCache::open(&root, &cache),
                            ) {
                                // The request stays stored and wakes this worker again.
                                (Ok(None), _) => None,
                                (Ok(Some(index)), Ok(preparation)) => Some(WorkerContext {
                                    root: root.clone(),
                                    cache: cache.clone(),
                                    _lease: lease,
                                    index,
                                    preparation,
                                }),
                                (Err(error), _) | (_, Err(error)) => {
                                    record_worker_error(&root, &cache, &error.to_string());
                                    None
                                }
                            }
                        }
                        Ok(None) => None,
                        Err(error) => {
                            record_worker_error(&root, &cache, &error.to_string());
                            None
                        }
                    };
                }
                // The worker owns this connection for its lifetime. A failed
                // sweep remains persisted and is visible through status/wait.
                if let Some(context) = context.as_mut()
                    && let Err(error) =
                        prepare_store(&context.root, &context.cache).and_then(|()| {
                            process_pending_context(
                                &mut context.index,
                                &mut context.preparation,
                                worker.as_mut(),
                                reset_terminal,
                            )
                        })
                {
                    record_worker_error_in_cache(&mut context.preparation, &error.to_string());
                }
                if let Ok(mut epoch) = wake.epoch.lock() {
                    *epoch = epoch.wrapping_add(1);
                    wake.changed.notify_all();
                }
            }
        }
    }
}

/// Makes the root's vector store usable before missing vectors are computed. Older
/// caches that cannot be moved stay in place; the router sweep reports them.
fn prepare_store(root: &Path, cache: &Path) -> Result<()> {
    #[cfg(feature = "semantic")]
    crate::vector_upkeep::prepare_store(root, cache)?;
    #[cfg(not(feature = "semantic"))]
    let _ = (root, cache);
    Ok(())
}

fn no_published_generation() -> IndexError {
    coded!(
        PreparationUnavailable,
        "no published source generation; run `trufflepig index` first"
    )
    .into()
}

fn request_schedule(root: &Path, cache: &Path) -> Result<ScheduleReceipt> {
    request_schedule_with_reset_inner(root, cache, false)
}

fn request_schedule_with_reset(root: &Path, cache: &Path) -> Result<ScheduleReceipt> {
    request_schedule_with_reset_inner(root, cache, true)
}

fn request_schedule_with_reset_inner(
    root: &Path,
    cache: &Path,
    reset_terminal: bool,
) -> Result<ScheduleReceipt> {
    let Some(index) = open_index(root, cache)? else {
        let mut preparation = preparation_cache::PreparationCache::open(root, cache)?;
        return Ok(ScheduleReceipt {
            captured_generation: None,
            coalesced: preparation.request_first_generation()?,
        });
    };
    let published = read_published_generation(&index)?;
    let generation = published.generation;
    let mut preparation = preparation_cache::PreparationCache::open(root, cache)?;
    preparation.bind_epoch(&published)?;
    let requested = preparation.request(generation)?;
    let reset = reset_terminal && preparation.reset_terminal(generation)?;
    Ok(ScheduleReceipt {
        captured_generation: Some(generation),
        coalesced: requested && !reset,
    })
}

fn process_pending_context<W: EmbeddingWorker + ?Sized>(
    index: &mut Connection,
    preparation: &mut preparation_cache::PreparationCache,
    worker: &mut W,
    reset_terminal: bool,
) -> Result<()> {
    let mut reset_terminal = reset_terminal;
    loop {
        let published = read_published_generation(index)?;
        let current_generation = published.generation;
        if current_generation <= 0 {
            return Ok(());
        }
        preparation.bind_epoch(&published)?;
        preparation.supersede_older(current_generation)?;
        let requested = preparation.requested_generation()?.max(current_generation);
        let generation = requested.min(current_generation);
        let Some(run) = prepare_generation(index, preparation, worker, generation, reset_terminal)?
        else {
            return Ok(());
        };
        if run.state == PreparationState::Superseded {
            reset_terminal = false;
            continue;
        }
        // A terminal run is the one sweep for this committed generation.
        return Ok(());
    }
}

fn prepare_generation<W: EmbeddingWorker + ?Sized>(
    index: &mut Connection,
    preparation: &mut preparation_cache::PreparationCache,
    worker: &mut W,
    generation: i64,
    reset_terminal: bool,
) -> Result<Option<preparation_cache::RunRecord>> {
    let (observed, total) = snapshot_size(index, generation)?;
    if observed != generation {
        preparation.supersede_generation(
            generation,
            total,
            "source generation changed before preparation started",
        )?;
        return preparation.run(generation);
    }
    let existing = preparation.run(generation)?;
    if reset_terminal || existing.as_ref().is_none_or(|run| !run.state.terminal()) {
        let (keys_observed, current_keys) = snapshot_content_keys(index, generation, total)?;
        if keys_observed != generation {
            preparation.supersede_generation(
                generation,
                total,
                "source generation changed before preparation started",
            )?;
            return preparation.run(generation);
        }
        preparation.prune_completions(current_keys.iter())?;
    }
    let run = preparation.begin(generation, total, reset_terminal)?;
    if run.state.terminal() {
        return Ok(Some(run));
    }
    let mut progress = RunCounters {
        cursor: run.cursor.min(total),
        cached: run.cached,
        missing: run.missing,
        failures: run.failures,
    };
    while progress.cursor < total {
        if read_generation(index)? != generation {
            return finish_run(
                preparation,
                generation,
                PreparationState::Superseded,
                &progress,
                total,
                Some("source generation superseded during preparation"),
            );
        }
        let (observed, units) = snapshot_units(index, generation, progress.cursor)?;
        if observed != generation {
            return finish_run(
                preparation,
                generation,
                PreparationState::Superseded,
                &progress,
                total,
                Some("source generation superseded during snapshot"),
            );
        }
        if units.is_empty() {
            break;
        }
        let pending = pending_inputs(preparation, &units)?;
        if let Some(error) = run_pending_with_retry(preparation, worker, &pending)? {
            return finish_run(
                preparation,
                generation,
                PreparationState::Failed,
                &progress,
                total,
                Some(&error),
            );
        }
        let cache_snapshot = preparation.snapshot()?;
        let (window_cached, window_missing, window_failures) =
            classify_units(preparation, &units, &cache_snapshot)?;
        progress.cached = progress.cached.saturating_add(window_cached);
        progress.missing = progress.missing.saturating_add(window_missing);
        progress.failures = progress.failures.saturating_add(window_failures);
        progress.cursor = progress.cursor.saturating_add(units.len());
        preparation.progress(
            generation,
            progress.cursor,
            total,
            progress.cached,
            progress.missing,
            progress.failures,
        )?;
    }
    finalize_generation(index, preparation, generation, &progress, total)
}

fn finalize_generation(
    index: &mut Connection,
    preparation: &mut preparation_cache::PreparationCache,
    generation: i64,
    progress: &RunCounters,
    total: usize,
) -> Result<Option<preparation_cache::RunRecord>> {
    let (observed, _, final_cached, final_missing, final_failures) =
        current_counts(index, preparation, generation)?;
    if observed != generation {
        return finish_run(
            preparation,
            generation,
            PreparationState::Superseded,
            progress,
            total,
            Some("source generation superseded after inference"),
        );
    }
    let final_progress = RunCounters {
        cursor: progress.cursor,
        cached: final_cached,
        missing: final_missing,
        failures: final_failures,
    };
    let (state, error) = if final_failures > 0 {
        (
            PreparationState::Failed,
            Some("one or more content units failed inference"),
        )
    } else if final_missing > 0 {
        // A finite sweep that cannot retain its vectors must terminate rather
        // than evicting and recomputing forever.
        (
            PreparationState::Capacity,
            Some("embedding cache capacity cannot retain all content"),
        )
    } else {
        (PreparationState::Completed, None)
    };
    finish_run(
        preparation,
        generation,
        state,
        &final_progress,
        total,
        error,
    )
}

struct RunCounters {
    cursor: usize,
    cached: usize,
    missing: usize,
    failures: usize,
}

fn finish_run(
    preparation: &mut preparation_cache::PreparationCache,
    generation: i64,
    state: PreparationState,
    progress: &RunCounters,
    total: usize,
    error: Option<&str>,
) -> Result<Option<preparation_cache::RunRecord>> {
    preparation.finish(
        generation,
        state,
        progress.cursor,
        total,
        progress.cached,
        progress.missing,
        progress.failures,
        error,
    )?;
    preparation.run(generation)
}

fn run_pending_with_retry<W: EmbeddingWorker + ?Sized>(
    preparation: &mut preparation_cache::PreparationCache,
    worker: &mut W,
    pending: &[EmbeddingInput],
) -> Result<Option<String>> {
    let retry_started = Instant::now();
    let mut retry_delay = Duration::from_millis(50);
    loop {
        let inference =
            preparation_worker::run_batches_grouped(worker, pending, |batch, results| {
                let mut completed = Vec::with_capacity(results.len());
                for (input, result) in batch.iter().zip(results) {
                    match result {
                        Ok(embedding) => completed.push((input.content_key.clone(), embedding)),
                        Err(error) => preparation.fail(&input.content_key, &error.to_string())?,
                    }
                }
                preparation.complete_many(completed)
            });
        match inference {
            Ok(()) => return Ok(None),
            Err(error) if worker.is_retryable_batch_error(&error) => {
                if retry_started.elapsed() >= RETRY_WINDOW {
                    return Ok(Some(
                        "preparation_worker_timeout: retry window exhausted".to_owned(),
                    ));
                }
                thread::sleep(retry_delay);
                retry_delay = (retry_delay * 2).min(Duration::from_secs(1));
            }
            Err(error) if worker.batch_error_is_unit_failure(&error) => {
                for input in pending {
                    preparation.fail(&input.content_key, &error.to_string())?;
                }
                return Ok(None);
            }
            Err(error) => return Ok(Some(error.to_string())),
        }
    }
}

fn pending_inputs(
    preparation: &preparation_cache::PreparationCache,
    units: &[EmbeddingInput],
) -> Result<Vec<EmbeddingInput>> {
    let cache_snapshot = preparation.snapshot()?;
    let mut pending = Vec::with_capacity(units.len());
    let mut seen = HashMap::with_capacity(units.len());
    for unit in units {
        if preparation.is_cached_in(&unit.content_key, &cache_snapshot)?
            || preparation
                .completion(&unit.content_key)?
                .is_some_and(|done| !done)
        {
            continue;
        }
        if seen.insert(unit.content_key.clone(), ()).is_none() {
            pending.push(unit.clone());
        }
    }
    Ok(pending)
}

fn classify_units(
    preparation: &preparation_cache::PreparationCache,
    units: &[EmbeddingInput],
    cache_snapshot: &preparation_cache::CachedSnapshot,
) -> Result<(usize, usize, usize)> {
    let mut cached = 0;
    let mut missing = 0;
    let mut failures = 0;
    for unit in units {
        if preparation.is_cached_in(&unit.content_key, cache_snapshot)? {
            cached += 1;
        } else if preparation
            .completion(&unit.content_key)?
            .is_some_and(|done| !done)
        {
            failures += 1;
        } else {
            missing += 1;
        }
    }
    Ok((cached, missing, failures))
}

fn current_status(
    index: &mut Connection,
    preparation: &mut preparation_cache::PreparationCache,
) -> Result<PreparationStatus> {
    let published = read_published_generation(index)?;
    let generation = published.generation;
    if generation <= 0 {
        return Ok(PreparationStatus::unpublished());
    }
    preparation.bind_epoch(&published)?;
    let (observed, total, cached, missing, failures) =
        current_counts(index, preparation, generation)?;
    if observed != generation {
        return current_status(index, preparation);
    }
    preparation.counts_for_status(generation, total, cached, missing, failures)
}

fn wait_from_run(generation: i64, run: preparation_cache::RunRecord) -> PreparationWait {
    let status = PreparationStatus {
        generation,
        state: run.state,
        cursor: run.cursor,
        total: run.total,
        cached: run.cached,
        missing: run.missing,
        failures: run.failures,
        error: run.error,
    };
    PreparationWait {
        captured_generation: generation,
        state: status.state,
        status,
    }
}

fn superseded_status(
    generation: i64,
    preparation: &preparation_cache::PreparationCache,
) -> PreparationStatus {
    let run = preparation.run(generation).ok().flatten();
    let (cursor, total, cached, missing, failures, error) = run
        .map(|run| {
            (
                run.cursor,
                run.total,
                run.cached,
                run.missing,
                run.failures,
                run.error,
            )
        })
        .unwrap_or_default();
    PreparationStatus {
        generation,
        state: PreparationState::Superseded,
        cursor,
        total,
        cached,
        missing,
        failures,
        error,
    }
}

fn timeout_wait(generation: i64) -> PreparationWait {
    let status = PreparationStatus {
        generation,
        state: PreparationState::Failed,
        cursor: 0,
        total: 0,
        cached: 0,
        missing: 0,
        failures: 0,
        error: Some("preparation_wait_timeout".into()),
    };
    PreparationWait {
        captured_generation: generation,
        state: PreparationState::Failed,
        status,
    }
}

fn record_worker_error_in_cache(
    preparation: &mut preparation_cache::PreparationCache,
    message: &str,
) {
    let Ok(requested) = preparation.requested_generation() else {
        return;
    };
    if requested > 0 {
        let _ = preparation.record_worker_error(requested, message);
    }
}

fn record_worker_error(root: &Path, cache: &Path, message: &str) {
    let Ok(mut preparation) = preparation_cache::PreparationCache::open(root, cache) else {
        return;
    };
    record_worker_error_in_cache(&mut preparation, message);
}

#[cfg(test)]
mod tests;
