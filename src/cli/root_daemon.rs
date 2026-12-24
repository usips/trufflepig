//! The per-root index daemon: query workers read the published index while the
//! maintenance thread reconciles, schedules preparation, and runs probes.
mod build_slots;
mod repeated_error;
mod request_classification;
pub(crate) use request_classification::{
    ClassifiedDaemonRequest, classify as classify_daemon_request,
};

use super::{
    Arguments, dispatch::local_with_session, emission, parse, semantic_commands::PreparationHandle,
};
use crate::cli_errors::{CodedContext, is_index_warming};
use crate::{
    daemon::{self, AcceptedRequest, DaemonHandler},
    diagnostics::DiagnosticQueue,
};
use anyhow::Result;
use arc_swap::ArcSwapOption;
use build_slots::{BuildSlot, BuildSlots};
use repeated_error::RepeatedError;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};
use tp_index::{
    semantic_runtime::SemanticSession,
    store::{Store, is_index_writer_active, needs_full_build, take_republish_request},
};

const PREPARATION_CHECK_INTERVAL: Duration = Duration::from_secs(1);
/// Least time between integrity probes when publications follow each other.
const PROBE_INTERVAL: Duration = Duration::from_secs(30);

/// Serves `root` from `cache` in the foreground until stopped or the root is gone.
/// The socket binds before any database work: the initial reconcile creates the
/// schema and opens the diagnostics journal while reads answer `index_warming`.
pub(super) fn serve(root: &Path, cache: &Path, options: &Arguments) -> Result<()> {
    let history_cache = options.resolved_history_cache.clone().or_else(|| {
        tp_history::history_worker::resolve_cache(
            root,
            options.cache.as_deref(),
            options.history_cache.as_deref(),
        )
        .ok()
    });
    let _heartbeat = history_cache
        .as_ref()
        .and_then(|path| tp_history::history_worker::Heartbeat::start(root, path).ok());
    let mut root_daemon = RootDaemon::open(root, cache, options);
    // An isolated cache is outside the base the other daemons share.
    root_daemon.build = super::cache_base()
        .ok()
        .filter(|base| cache.starts_with(base))
        .map(|base| Mutex::new(BuildQueue::new(&base)));
    daemon::serve(root, cache, root_daemon)
}

/// Per-root daemon state; requests hold no lock across their dispatch.
pub(crate) struct RootDaemon {
    root: PathBuf,
    cache: PathBuf,
    diagnostics: crate::diagnostics::DiagnosticsMode,
    preparation: PreparationHandle,
    /// Opened by the first reconcile and replaced after `forget-logs`;
    /// lock-free reads hand each request a cloned handle.
    log_queue: ArcSwapOption<DiagnosticQueue>,
    journal_opened: AtomicBool,
    /// Generation the last reconcile left published; 0 before the first one.
    published: AtomicI64,
    maintenance: Mutex<MaintenanceClock>,
    preparation_errors: RepeatedError,
    /// Absent when nothing limits this daemon's whole-index builds.
    build: Option<Mutex<BuildQueue>>,
    waiting_to_build: AtomicBool,
}

struct BuildQueue {
    slots: BuildSlots,
    /// A reader has met the missing index since the last build.
    asked: bool,
    held: Option<BuildSlot>,
}

impl BuildQueue {
    fn new(cache_base: &Path) -> Self {
        Self {
            slots: BuildSlots::new(cache_base),
            asked: false,
            held: None,
        }
    }

    /// Gives back everything other daemons could be waiting for.
    fn leave(&mut self) {
        self.slots.leave_line();
        self.held = None;
    }
}

struct MaintenanceClock {
    last_probe: Instant,
    /// Generation the last probe checked, so an idle index is not probed again.
    probed: i64,
    last_preparation_check: Instant,
}

impl RootDaemon {
    pub(crate) fn open(root: &Path, cache: &Path, options: &Arguments) -> Self {
        let diagnostics = emission::diagnostics_mode(options);
        Self {
            root: root.to_owned(),
            cache: cache.to_owned(),
            diagnostics,
            preparation: super::semantic_commands::open_preparation(root),
            log_queue: ArcSwapOption::empty(),
            journal_opened: AtomicBool::new(false),
            published: AtomicI64::new(0),
            maintenance: Mutex::new(MaintenanceClock {
                last_probe: Instant::now(),
                probed: 0,
                last_preparation_check: Instant::now(),
            }),
            preparation_errors: RepeatedError::default(),
            build: None,
            waiting_to_build: AtomicBool::new(false),
        }
    }

    fn log_queue(&self) -> Option<Arc<DiagnosticQueue>> {
        self.log_queue.load_full()
    }

    fn reopen_journal(&self) {
        self.log_queue.store(
            DiagnosticQueue::open(&self.cache, self.diagnostics)
                .ok()
                .map(Arc::new),
        );
    }

    /// Wakes a requested preparation. A failure is retried every tick and never
    /// fails the reconcile that keeps searches current.
    fn wake_preparation(&self) {
        if let Err(error) = schedule_pending_preparation(&self.preparation, &self.root, &self.cache)
        {
            self.preparation_errors
                .report("semantic preparation scheduling", &error);
        }
    }

    fn probe(&self) {
        let Ok(store) = Store::open(&self.root, &self.cache) else {
            return;
        };
        let Ok(report) = tp_index::probes::doctor(&store, &self.cache, &SemanticSession::default())
        else {
            return;
        };
        let failed = report
            .probes
            .iter()
            .any(|p| matches!(p.outcome, tp_index::probes::ProbeOutcome::Failed));
        let mut event = crate::diagnostics::RequestEvent::new(
            tp_kernel::request_context::RequestContext::new(None, None),
            crate::diagnostics::Operation::Doctor,
            if failed {
                crate::diagnostics::Outcome::Failure
            } else {
                crate::diagnostics::Outcome::Success
            },
        );
        event.stage = crate::diagnostics::EventStage::Maintenance;
        event.coverage = Some(report.coverage);
        event.probes = report.probes;
        if let Some(queue) = self.log_queue() {
            queue.record(event);
        }
    }
}

impl DaemonHandler for RootDaemon {
    fn request(&self, request: AcceptedRequest) -> Result<String> {
        let options = parse(&request.args)?;
        let output = local_with_session(
            &self.root,
            &self.cache,
            &options,
            true,
            &mut SemanticSession::default(),
            &request.context,
            self.log_queue().as_deref(),
            Some(&self.preparation),
            &request.deadline,
        );
        if output.is_ok()
            && options
                .words
                .first()
                .is_some_and(|verb| verb == "forget-logs")
        {
            self.reopen_journal();
        }
        match output {
            Err(error)
                if is_index_warming(&error) && self.waiting_to_build.load(Ordering::Acquire) =>
            {
                Err(error
                    .with_coded_context(|| coded!(IndexWarming, "waiting for another index build")))
            }
            output => output,
        }
    }

    /// Whole-index builds wait for a slot; incremental passes never do.
    fn may_reconcile(&self) -> bool {
        let Some(mut build) = self.build.as_ref().and_then(|build| build.lock().ok()) else {
            return true;
        };
        if !needs_full_build(&self.cache) {
            // Another process may have built the index this daemon waited for.
            build.leave();
            self.waiting_to_build.store(false, Ordering::Release);
            return true;
        }
        build.asked |= take_republish_request(&self.cache);
        if is_index_writer_active(&self.cache) {
            // A slot would sit idle until that process is done, and it may well
            // publish the index this daemon wants.
            build.leave();
        } else {
            let asked = build.asked;
            build.held = build.slots.try_take(asked);
        }
        let granted = build.held.is_some();
        self.waiting_to_build.store(!granted, Ordering::Release);
        granted
    }

    fn reconcile(&self) -> Result<()> {
        if !self.journal_opened.swap(true, Ordering::AcqRel) {
            self.reopen_journal();
        }
        // Frees the slot however the pass ends.
        let _slot = self.build.as_ref().and_then(|build| {
            let mut build = build.lock().ok()?;
            build.asked = false;
            build.held.take()
        });
        let mut store = Store::open(&self.root, &self.cache)?;
        store.index()?;
        self.published.store(store.generation()?, Ordering::Release);
        drop(store);
        self.wake_preparation();
        Ok(())
    }

    fn maintenance_ended(&self) {
        if let Some(mut build) = self.build.as_ref().and_then(|build| build.lock().ok()) {
            build.leave();
        }
    }

    fn idle(&self) {
        let Ok(mut clock) = self.maintenance.lock() else {
            return;
        };
        if clock.last_preparation_check.elapsed() >= PREPARATION_CHECK_INTERVAL {
            self.wake_preparation();
            clock.last_preparation_check = Instant::now();
        }
        let published = self.published.load(Ordering::Acquire);
        if published != clock.probed && clock.last_probe.elapsed() >= PROBE_INTERVAL {
            self.probe();
            clock.probed = published;
            clock.last_probe = Instant::now();
        }
    }

    fn can_idle_exit(&self) -> bool {
        !self.preparation.is_busy()
    }
}

/// Re-wakes a manager after indexing when a persisted preparation request was
/// made while no root daemon was serving. The marker keeps preparation opt-in.
pub(super) fn schedule_pending_preparation(
    manager: &PreparationHandle,
    root: &Path,
    cache: &Path,
) -> Result<()> {
    super::semantic_commands::schedule_pending(manager, root, cache)
}

#[cfg(test)]
mod tests;
