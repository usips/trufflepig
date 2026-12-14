//! Fixed worker threads draining a bounded request queue: a full queue refuses
//! work instead of letting accepted connections wait unread. A panicking job
//! never takes its worker down.
use crossbeam_utils::CachePadded;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// One unit of daemon work: read a request, dispatch it, write its reply.
pub type PooledJob = Box<dyn FnOnce() + Send + 'static>;

/// Worker and queue sizes for one daemon tier.
#[derive(Clone, Copy, Debug)]
pub struct PoolSize {
    pub workers: usize,
    pub queue: usize,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RequestLane {
    Query,
    Maintenance,
    Regex,
    Semantic,
    /// `board` and `feedback`, which the router answers in-process; a reserved
    /// lane keeps them available while source proxies fill `Query`.
    Board,
    /// The `system status` probe that precedes Board dispatch; it never waits
    /// behind the Board work it checks.
    Control,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RequestClass {
    pub lane: RequestLane,
    pub verb: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PoolSubmitCause {
    Full,
    Closed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PoolSnapshot {
    pub queue_depth: usize,
    pub queue_capacity: usize,
    pub active_verb: Option<&'static str>,
}

struct QueuedJob {
    verb: Option<&'static str>,
    job: PooledJob,
}

#[derive(Default)]
struct PoolMetrics {
    queue_depth: usize,
    active_verbs: Vec<Option<&'static str>>,
}

/// Router: many clients, each request waits on a coordinator or root daemon.
pub const ROUTER_POOL: PoolSize = PoolSize {
    workers: 16,
    queue: 64,
};
/// Workspace coordinator: fans each query out across members.
pub const COORDINATOR_POOL: PoolSize = PoolSize {
    workers: 8,
    queue: 64,
};
/// Per-root daemon: query-only reads beside the reconciler's writer.
pub const ROOT_POOL: PoolSize = PoolSize {
    workers: 4,
    queue: 64,
};

/// Threads sharing one bounded queue. Workers spawn lazily up to `max_workers`
/// so unused daemon lanes hold zero OS threads. Shutdown rejects queued work
/// after the drain window and detaches any worker whose active request has not finished.
pub struct RequestPool {
    name: String,
    sender: Mutex<Option<mpsc::SyncSender<QueuedJob>>>,
    receiver: Arc<Mutex<mpsc::Receiver<QueuedJob>>>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    max_workers: usize,
    /// Jobs queued or running.
    pending: Arc<CachePadded<AtomicUsize>>,
    shutting_down: Arc<AtomicBool>,
    metrics: Arc<Mutex<PoolMetrics>>,
    queue_capacity: usize,
}

impl RequestPool {
    pub fn new(name: &str, size: PoolSize) -> std::io::Result<Self> {
        let max_workers = size.workers.max(1);
        let (sender, receiver) = mpsc::sync_channel::<QueuedJob>(size.queue);
        let receiver = Arc::new(Mutex::new(receiver));
        let pending = Arc::new(CachePadded::new(AtomicUsize::new(0)));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let metrics = Arc::new(Mutex::new(PoolMetrics {
            queue_depth: 0,
            active_verbs: vec![None; max_workers],
        }));
        Ok(Self {
            name: name.to_owned(),
            sender: Mutex::new(Some(sender)),
            receiver,
            workers: Mutex::new(Vec::new()),
            max_workers,
            pending,
            shutting_down,
            metrics,
            queue_capacity: size.queue,
        })
    }

    #[expect(
        clippy::print_stderr,
        reason = "daemon worker spawn failure diagnostic on stderr"
    )]
    fn ensure_workers(&self, needed: usize) {
        let target = needed.min(self.max_workers);
        let mut workers = self
            .workers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        while workers.len() < target {
            let index = workers.len();
            let (receiver, pending, shutting_down, metrics) = (
                Arc::clone(&self.receiver),
                Arc::clone(&self.pending),
                Arc::clone(&self.shutting_down),
                Arc::clone(&self.metrics),
            );
            match std::thread::Builder::new()
                .name(format!("{}-{index}", self.name))
                .spawn(move || {
                    loop {
                        if shutting_down.load(Ordering::Acquire) {
                            return;
                        }
                        // The guard drops at the end of this statement, so
                        // jobs run without holding the queue lock.
                        let job = receiver.lock().map(|queue| queue.recv());
                        let Ok(Ok(queued)) = job else {
                            return;
                        };
                        if let Ok(mut metrics) = metrics.lock() {
                            metrics.queue_depth = metrics.queue_depth.saturating_sub(1);
                            metrics.active_verbs[index] = queued.verb;
                        }
                        if shutting_down.load(Ordering::Acquire) {
                            drop(queued);
                            clear_active(&metrics, index);
                            pending.fetch_sub(1, Ordering::AcqRel);
                            return;
                        }
                        // Jobs answer their own panics; this keeps the worker.
                        let _ = catch_unwind(AssertUnwindSafe(queued.job));
                        clear_active(&metrics, index);
                        pending.fetch_sub(1, Ordering::AcqRel);
                    }
                }) {
                Ok(handle) => workers.push(handle),
                Err(error) => {
                    eprintln!("trufflepig: failed to spawn {}-{index}: {error}", self.name);
                    break;
                }
            }
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Queued and active jobs currently tracked by this lane.
    pub fn pending_count(&self) -> usize {
        self.pending.load(Ordering::Acquire)
    }

    /// Number of OS worker threads spawned so far for this lane.
    #[cfg(test)]
    pub fn spawned_workers(&self) -> usize {
        self.workers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .len()
    }

    /// Queues `job`, handing it back when every worker is busy and the queue is full.
    pub fn submit(&self, job: PooledJob) -> Result<(), PooledJob> {
        self.submit_inner(None, job).map_err(|(_, job)| job)
    }

    /// Queues daemon work with a stable request verb for pool diagnostics.
    pub fn submit_labeled(
        &self,
        verb: &'static str,
        job: PooledJob,
    ) -> Result<(), (PoolSubmitCause, PooledJob)> {
        self.submit_inner(Some(verb), job)
    }

    fn submit_inner(
        &self,
        verb: Option<&'static str>,
        job: PooledJob,
    ) -> Result<(), (PoolSubmitCause, PooledJob)> {
        let sender_guard = self
            .sender
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if self.shutting_down.load(Ordering::Acquire) {
            return Err((PoolSubmitCause::Closed, job));
        }
        let Some(sender) = sender_guard.as_ref() else {
            return Err((PoolSubmitCause::Closed, job));
        };
        let mut metrics = self
            .metrics
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let inflight = self.pending.fetch_add(1, Ordering::AcqRel) + 1;
        match sender.try_send(QueuedJob { verb, job }) {
            Ok(()) => {
                metrics.queue_depth += 1;
                drop(metrics);
                drop(sender_guard);
                self.ensure_workers(inflight);
                Ok(())
            }
            Err(mpsc::TrySendError::Full(queued)) => {
                self.pending.fetch_sub(1, Ordering::AcqRel);
                Err((PoolSubmitCause::Full, queued.job))
            }
            Err(mpsc::TrySendError::Disconnected(queued)) => {
                self.pending.fetch_sub(1, Ordering::AcqRel);
                Err((PoolSubmitCause::Closed, queued.job))
            }
        }
    }

    pub fn snapshot(&self) -> PoolSnapshot {
        let metrics = self
            .metrics
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        PoolSnapshot {
            queue_depth: metrics.queue_depth,
            queue_capacity: self.queue_capacity,
            active_verb: metrics.active_verbs.iter().flatten().next().copied(),
        }
    }

    /// Waits up to `limit` for every queued and running job to finish.
    pub fn drain(&self, limit: Duration) -> bool {
        let started = Instant::now();
        while self.pending.load(Ordering::Acquire) > 0 {
            if started.elapsed() >= limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// Refuses new work and lets idle workers exit before the process shuts down.
    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        let mut sender = self
            .sender
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        sender.take();
        drop(sender);
        let receiver = self
            .receiver
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        while let Ok(job) = receiver.try_recv() {
            drop(job);
            if let Ok(mut metrics) = self.metrics.lock() {
                metrics.queue_depth = metrics.queue_depth.saturating_sub(1);
            }
            self.pending.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn clear_active(metrics: &Mutex<PoolMetrics>, index: usize) {
    if let Ok(mut metrics) = metrics.lock() {
        metrics.active_verbs[index] = None;
    }
}

impl Drop for RequestPool {
    fn drop(&mut self) {
        self.shutdown();
        let workers = self
            .workers
            .get_mut()
            .unwrap_or_else(|poison| poison.into_inner());
        for worker in workers.drain(..) {
            // A request that outlives the daemon drain must not hold shutdown
            // open. Its worker is detached and the daemon process exits next.
            if worker.is_finished() {
                let _ = worker.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn request_pool_runs_jobs_in_parallel_and_refuses_when_full() {
        let pool = RequestPool::new(
            "test-pool",
            PoolSize {
                workers: 2,
                queue: 1,
            },
        )
        .unwrap();
        let started = Arc::new(Barrier::new(3));
        let release = Arc::new(Barrier::new(3));
        for _ in 0..2 {
            let (started, release) = (Arc::clone(&started), Arc::clone(&release));
            let mut job: PooledJob = Box::new(move || {
                started.wait();
                release.wait();
            });
            // Until a worker is waiting, the one-slot queue may still hold the first job.
            while let Err(refused) = pool.submit(job) {
                job = refused;
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        // Both workers are inside their jobs: the queue holds one, refuses the next.
        started.wait();
        let (ran, runs) = mpsc::channel();
        assert!(pool.submit(Box::new(move || ran.send(()).unwrap())).is_ok());
        assert!(pool.submit(Box::new(|| {})).is_err());
        release.wait();
        assert!(pool.drain(Duration::from_secs(1)));
        drop(pool);
        assert!(
            runs.try_recv().is_ok(),
            "queued job ran before the pool joined"
        );
    }

    #[test]
    fn labeled_snapshot_separates_queued_jobs_from_active_work() {
        let pool = RequestPool::new(
            "snapshot-pool",
            PoolSize {
                workers: 1,
                queue: 1,
            },
        )
        .unwrap();
        let (started, started_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        assert!(
            pool.submit_labeled(
                "hist-index",
                Box::new(move || {
                    started.send(()).unwrap();
                    release_rx.recv().unwrap();
                }),
            )
            .is_ok()
        );
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        let active = pool.snapshot();
        assert_eq!(active.queue_depth, 0);
        assert_eq!(active.queue_capacity, 1);
        assert_eq!(active.active_verb, Some("hist-index"));

        assert!(pool.submit_labeled("queued", Box::new(|| {})).is_ok());
        let queued = pool.snapshot();
        assert_eq!(queued.queue_depth, 1);
        assert_eq!(queued.queue_capacity, 1);
        assert_eq!(queued.active_verb, Some("hist-index"));
        let Err((cause, _job)) = pool.submit_labeled("overflow", Box::new(|| {})) else {
            panic!("full pool accepted another job");
        };
        assert_eq!(cause, PoolSubmitCause::Full);

        release.send(()).unwrap();
        assert!(pool.drain(Duration::from_secs(1)));
        let idle = pool.snapshot();
        assert_eq!(idle.queue_depth, 0);
        assert_eq!(idle.active_verb, None);
    }

    #[test]
    fn dropping_pool_does_not_join_a_blocked_request() {
        let pool = RequestPool::new(
            "blocked-pool",
            PoolSize {
                workers: 1,
                queue: 1,
            },
        )
        .unwrap();
        let (started, started_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let (finished, finished_rx) = mpsc::channel();
        assert!(
            pool.submit(Box::new(move || {
                let _ = started.send(());
                let _ = release_rx.recv();
                let _ = finished.send(());
            }))
            .is_ok()
        );
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        let (queued_ran, queued_ran_rx) = mpsc::channel();
        let (queued_dropped, queued_dropped_rx) = mpsc::channel();
        struct DropSignal(mpsc::Sender<()>);
        impl Drop for DropSignal {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let signal = DropSignal(queued_dropped);
        assert!(
            pool.submit(Box::new(move || {
                let _signal = signal;
                let _ = queued_ran.send(());
            }))
            .is_ok()
        );

        let (dropped, dropped_rx) = mpsc::channel();
        let dropping = std::thread::spawn(move || {
            drop(pool);
            let _ = dropped.send(());
        });
        dropped_rx
            .recv_timeout(Duration::from_millis(100))
            .expect("pool drop joined a request that had not finished");
        queued_dropped_rx
            .recv_timeout(Duration::from_millis(100))
            .expect("pool shutdown retained a queued request");
        assert!(queued_ran_rx.try_recv().is_err());

        release.send(()).unwrap();
        finished_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        dropping.join().unwrap();
    }

    #[test]
    fn request_pool_spawns_workers_lazily_up_to_cap() {
        let pool = RequestPool::new(
            "lazy-pool",
            PoolSize {
                workers: 4,
                queue: 8,
            },
        )
        .unwrap();
        assert_eq!(pool.spawned_workers(), 0);
        let (done, done_rx) = mpsc::channel();
        assert!(
            pool.submit(Box::new(move || {
                let _ = done.send(());
            }))
            .is_ok()
        );
        done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(pool.spawned_workers(), 1);
    }
}
