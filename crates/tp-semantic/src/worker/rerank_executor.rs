//! The reranking lane: its own load/unload lifecycle and executor thread,
//! independent of the embedding engine so both can run on separate GPUs.

use super::engine::{RerankEngine, open_rerank_engine};
use super::load_retry::LoadRetry;
use super::protocol::{self, WorkerCommand, WorkerReply};
use super::worker_runtime::{
    QueuedConnection, RunningConnection, refuse_expired,
    worker_wake::{EventSender, WorkerWake},
    write_reply,
};
use crate::{VerifiedAssetDigests, runtime_config::InferenceConfig};
use std::{
    collections::VecDeque,
    os::unix::net::UnixStream,
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    thread,
    time::Instant,
};
use tp_kernel::coded_error::{CodedContext, format_chain};

/// Bounded executor command/event queue depth (at most one active job plus lifecycle control).
const EXECUTOR_CHANNEL_CAPACITY: usize = 8;

enum RerankExecutorCommand {
    Load(InferenceConfig),
    Execute(RunningConnection),
    Unload,
    Shutdown,
}

struct CompletedRerank {
    request: protocol::WorkerRequest,
    stream: UnixStream,
    inflight: super::admission::InflightTicket,
    result: Result<Vec<f32>, String>,
}

enum RerankExecutorEvent {
    Loaded(Result<(), String>),
    QueryCancelled,
    Completed(Box<CompletedRerank>),
    Unloaded,
}

/// Snapshot of rerank lane state for [`super::WorkerStatus`].
pub(super) struct RerankStatusFields {
    pub loaded: bool,
    pub gpu_uuid: Option<String>,
    pub error: Option<String>,
    pub pending: usize,
}

/// Owns the reranker's load state, its own FIFO queue, and its executor
/// thread. Mirrors the embedding executor in `worker.rs` but never blocks on
/// or competes with it: the two lanes load, run, and idle-unload separately.
pub(super) struct RerankLane {
    config: InferenceConfig,
    queue: VecDeque<QueuedConnection>,
    loading: bool,
    loaded: bool,
    load_error: Option<String>,
    load_retry: LoadRetry,
    active: bool,
    last_used: Option<Instant>,
    dropped_commands: u64,
    /// When the executor thread was found gone; it never comes back in this process.
    executor_lost: Option<Instant>,
    executor_send: SyncSender<RerankExecutorCommand>,
    executor_receive: Receiver<RerankExecutorEvent>,
}

impl RerankLane {
    /// Builds the lane and, when a reranker is configured, starts loading it
    /// immediately so the first `Rerank` request need not pay for a cold
    /// start it triggered itself.
    pub(super) fn new(
        config: InferenceConfig,
        wake: &WorkerWake,
    ) -> crate::semantic_error::Result<Self> {
        let (executor_send, executor_commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (executor_events, executor_receive) = wake.channel(EXECUTOR_CHANNEL_CAPACITY);
        thread::Builder::new()
            .name("semantic-rerank".into())
            .spawn(move || rerank_inference_loop(executor_commands, &executor_events))
            .with_coded_context(|| coded!(SemanticWorker, "start semantic rerank thread"))?;
        let rerank_enabled = config.rerank_enabled();
        let mut lane = Self {
            config,
            queue: VecDeque::new(),
            loading: false,
            loaded: false,
            load_error: None,
            load_retry: LoadRetry::default(),
            active: false,
            last_used: None,
            dropped_commands: 0,
            executor_lost: None,
            executor_send,
            executor_receive,
        };
        if rerank_enabled {
            lane.start_loader();
        }
        Ok(lane)
    }

    /// Queues a `Rerank` connection for FIFO dispatch.
    pub(super) fn enqueue(&mut self, item: QueuedConnection) {
        self.queue.push_back(item);
    }

    /// Validates the handshake and admission bounds for one `Rerank`
    /// request, replying with an error directly on either failure. When the
    /// reranker is not loaded, this starts (or lets run) its loader and
    /// replies `rerank_loading` immediately rather than parking the
    /// connection past its deadline; only a request to an already-loaded
    /// reranker is queued. `admission` is the same controller the embedding
    /// lane uses. `command` must be [`WorkerCommand::Rerank`].
    pub(super) fn admit(
        &mut self,
        handshake: &protocol::Handshake,
        admission: &super::AdmissionController,
        handshake_match: bool,
        command: WorkerCommand,
        mut stream: UnixStream,
    ) {
        let WorkerCommand::Rerank {
            root_id,
            query,
            documents,
            deadline_ms,
        } = command
        else {
            return;
        };
        if !handshake_match {
            let _ = write_reply(
                &mut stream,
                &WorkerReply::Error {
                    message: "handshake_mismatch: protocol, build, config, or model changed".into(),
                },
            );
            return;
        }
        if refuse_expired(&mut stream, deadline_ms) {
            return;
        }
        let bytes = query.len() + protocol::raw_input_bytes(&documents);
        let ticket = match admission.try_admit(1, bytes) {
            Ok(ticket) => ticket,
            Err(error) => {
                let _ = write_reply(
                    &mut stream,
                    &WorkerReply::Error {
                        message: error.to_string(),
                    },
                );
                return;
            }
        };
        if !self.loaded {
            let cooldown_blocks =
                self.load_error.is_some() && !self.load_retry.is_ready(Instant::now());
            if !self.loading && !cooldown_blocks {
                self.start_loader();
            }
            let message = self.load_error.clone().unwrap_or_else(|| {
                if self.loading {
                    coded!(RerankLoading, "reranker is loading").to_string()
                } else {
                    coded!(SemanticBusy, "reranker loader queue full").to_string()
                }
            });
            let _ = write_reply(&mut stream, &WorkerReply::Error { message });
            return;
        }
        self.enqueue(QueuedConnection::new(
            protocol::WorkerRequest {
                handshake: handshake.clone(),
                command: WorkerCommand::Rerank {
                    root_id,
                    query,
                    documents,
                    deadline_ms,
                },
            },
            stream,
            ticket,
        ));
    }

    pub(super) fn prune_queued(&mut self, now_ms: u64) {
        self.queue.retain_mut(|item| item.still_waiting(now_ms));
    }

    pub(super) fn queued(&self) -> impl Iterator<Item = &QueuedConnection> {
        self.queue.iter()
    }

    fn pending(&self) -> usize {
        self.queue.len() + usize::from(self.active)
    }

    /// Dispatches the next queued connection when the lane is idle. Returns
    /// whether it dispatched one, so the run loop can fold it into its
    /// overall `did_work` signal.
    pub(super) fn poll(&mut self) -> bool {
        if self.active || (self.loading && !self.loaded) {
            return false;
        }
        let Some(item) = self.queue.pop_front() else {
            return false;
        };
        self.process_at(item, Instant::now());
        true
    }

    fn process_at(&mut self, mut item: QueuedConnection, now: Instant) {
        let deadline_ms = match &item.request.command {
            WorkerCommand::Rerank { deadline_ms, .. } => *deadline_ms,
            _ => return,
        };
        if refuse_expired(&mut item.stream, deadline_ms) {
            return;
        }
        if let Some(error) = &self.load_error
            && !self.load_retry.is_ready(now)
        {
            let _ = write_reply(
                &mut item.stream,
                &WorkerReply::Error {
                    message: error.clone(),
                },
            );
            return;
        }
        if !self.loaded {
            if !self.loading {
                self.start_loader();
            }
            self.queue.push_front(item);
            return;
        }
        let connection = item.dispatch();
        self.active = true;
        match self
            .executor_send
            .try_send(RerankExecutorCommand::Execute(connection))
        {
            Ok(()) => {}
            Err(TrySendError::Full(RerankExecutorCommand::Execute(mut connection))) => {
                self.active = false;
                self.dropped_commands += 1;
                let _ = write_reply(
                    &mut connection.stream,
                    &WorkerReply::Error {
                        message: "rerank_unavailable: rerank executor queue full".into(),
                    },
                );
            }
            Err(TrySendError::Disconnected(RerankExecutorCommand::Execute(mut connection))) => {
                self.active = false;
                self.record_load_failure(
                    "rerank_unavailable: rerank executor exited".into(),
                    Instant::now(),
                );
                let _ = write_reply(
                    &mut connection.stream,
                    &WorkerReply::Error {
                        message: "rerank_unavailable: rerank executor exited".into(),
                    },
                );
            }
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.active = false;
            }
        }
    }

    fn start_loader(&mut self) {
        self.loading = true;
        match self
            .executor_send
            .try_send(RerankExecutorCommand::Load(self.config.clone()))
        {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.loading = false;
                self.dropped_commands += 1;
            }
            Err(TrySendError::Disconnected(_)) => {
                self.record_load_failure(
                    "rerank_unavailable: model loader exited".into(),
                    Instant::now(),
                );
            }
        }
    }

    fn record_load_failure(&mut self, error: String, now: Instant) {
        self.loading = false;
        self.loaded = false;
        self.load_error = Some(error);
        self.load_retry.failed(now);
    }

    /// Drains completed executor events, replying within each request's
    /// deadline. Returns whether it drained at least one event, so the run
    /// loop can fold it into its overall `did_work` signal.
    pub(super) fn pump(&mut self, now: Instant) -> bool {
        let mut did_work = false;
        loop {
            match self.executor_receive.try_recv() {
                Ok(RerankExecutorEvent::Loaded(Ok(()))) => {
                    did_work = true;
                    self.loading = false;
                    self.loaded = true;
                    self.load_retry.succeeded();
                    self.load_error = None;
                    self.last_used = Some(now);
                }
                Ok(RerankExecutorEvent::Loaded(Err(error))) => {
                    did_work = true;
                    self.record_load_failure(error, now);
                    self.drain_queue_with_error();
                }
                Ok(RerankExecutorEvent::QueryCancelled) => {
                    did_work = true;
                    self.active = false;
                }
                Ok(RerankExecutorEvent::Completed(completed)) => {
                    let CompletedRerank {
                        request,
                        mut stream,
                        inflight,
                        result,
                    } = *completed;
                    did_work = true;
                    self.active = false;
                    self.last_used = Some(now);
                    let deadline_ms = match request.command {
                        WorkerCommand::Rerank { deadline_ms, .. } => deadline_ms,
                        _ => 0,
                    };
                    if !refuse_expired(&mut stream, deadline_ms) {
                        match result {
                            Ok(values) => {
                                let _ = write_reply(&mut stream, &WorkerReply::Scores { values });
                            }
                            Err(error) => {
                                let _ = write_reply(
                                    &mut stream,
                                    &WorkerReply::Error { message: error },
                                );
                            }
                        }
                    }
                    drop(inflight);
                }
                Ok(RerankExecutorEvent::Unloaded) => {
                    did_work = true;
                    self.loaded = false;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) if self.executor_lost.is_some() => break,
                Err(TryRecvError::Disconnected) => {
                    self.executor_lost = Some(now);
                    did_work = true;
                    self.active = false;
                    let error = self
                        .load_error
                        .take()
                        .unwrap_or_else(|| "rerank_unavailable: rerank executor exited".into());
                    self.record_load_failure(error, now);
                    self.drain_queue_with_error();
                    break;
                }
            }
        }
        did_work
    }

    /// Replies `WorkerReply::Error` to every queued connection and drops
    /// their tickets, used when no queued request can be
    /// dispatched soon: a load failed or the executor thread has exited.
    fn drain_queue_with_error(&mut self) {
        let message = self
            .load_error
            .clone()
            .unwrap_or_else(|| "rerank_unavailable: rerank executor exited".into());
        while let Some(mut item) = self.queue.pop_front() {
            let _ = write_reply(
                &mut item.stream,
                &WorkerReply::Error {
                    message: message.clone(),
                },
            );
        }
    }

    /// Restarts the idle timer, loading an unloaded reranker unless its last load
    /// failed: only a request that needs scores retries that.
    pub(super) fn warm(&mut self, now: Instant) {
        self.last_used = Some(now);
        if self.config.rerank_enabled()
            && !self.loaded
            && !self.loading
            && self.load_error.is_none()
        {
            self.start_loader();
        }
    }

    pub(super) fn executor_lost(&self) -> Option<Instant> {
        self.executor_lost
    }

    /// True when no rerank model is loaded or loading and no rerank work is active or queued.
    pub(super) fn is_idle_unloaded(&self) -> bool {
        !self.loaded && !self.loading && !self.active && self.queue.is_empty()
    }

    /// Unloads the reranker after the configured idle period, independent of
    /// the embedding engine's own idle unload; without one it stays resident.
    pub(super) fn unload_idle(&mut self) {
        let Some(idle_unload) = self.config.idle_unload() else {
            return;
        };
        if !self.queue.is_empty() || self.loading || self.active || !self.loaded {
            return;
        }
        if self
            .last_used
            .is_some_and(|used| used.elapsed() >= idle_unload)
        {
            match self.executor_send.try_send(RerankExecutorCommand::Unload) {
                Ok(()) | Err(TrySendError::Disconnected(_)) => {
                    self.loaded = false;
                    self.last_used = None;
                }
                Err(TrySendError::Full(_)) => {
                    self.dropped_commands += 1;
                }
            }
        }
    }

    pub(super) fn status_fields(&self) -> RerankStatusFields {
        RerankStatusFields {
            loaded: self.loaded,
            gpu_uuid: self
                .config
                .rerank_enabled()
                .then(|| {
                    self.config
                        .rerank_gpu_uuid
                        .clone()
                        .or_else(|| self.config.gpu_uuid.clone())
                })
                .flatten(),
            error: self.load_error.clone(),
            pending: self.pending(),
        }
    }

    pub(super) fn shutdown(&self) {
        let _ = self.executor_send.try_send(RerankExecutorCommand::Shutdown);
    }
}

fn rerank_inference_loop(
    commands: Receiver<RerankExecutorCommand>,
    events: &EventSender<RerankExecutorEvent>,
) {
    let mut engine: Option<Box<dyn RerankEngine>> = None;
    // Lives as long as this thread, so a reload skips re-hashing the
    // reranker's multi-gigabyte external data when it is unchanged.
    let mut digests = VerifiedAssetDigests::default();
    for command in commands {
        match command {
            RerankExecutorCommand::Load(config) => {
                match open_rerank_engine(&config, &mut digests) {
                    Ok(opened) => {
                        engine = Some(opened);
                        let _ = events.send(RerankExecutorEvent::Loaded(Ok(())));
                    }
                    Err(error) => {
                        let _ = events.send(RerankExecutorEvent::Loaded(Err(format_chain(&error))));
                    }
                }
            }
            RerankExecutorCommand::Execute(mut connection) => {
                if !connection.begin_execution() {
                    let _ = events.send(RerankExecutorEvent::QueryCancelled);
                    continue;
                }
                let RunningConnection {
                    request,
                    stream,
                    inflight,
                    ..
                } = connection;
                let result = match (&mut engine, &request.command) {
                    (
                        Some(engine),
                        WorkerCommand::Rerank {
                            query, documents, ..
                        },
                    ) => engine
                        .rerank(query, documents)
                        .map_err(|error| format_chain(&error)),
                    (None, _) => Err("rerank_unavailable: engine unavailable".into()),
                    (Some(_), _) => Err("rerank_unavailable: invalid inference command".into()),
                };
                let _ = events.send(RerankExecutorEvent::Completed(Box::new(CompletedRerank {
                    request,
                    stream,
                    inflight,
                    result,
                })));
            }
            RerankExecutorCommand::Unload => {
                engine = None;
                trim_allocator();
                let _ = events.send(RerankExecutorEvent::Unloaded);
            }
            RerankExecutorCommand::Shutdown => break,
        }
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[expect(
    unsafe_code,
    reason = "glibc malloc_trim(0) hint after unloading rerank model"
)]
fn trim_allocator() {
    // SAFETY: malloc_trim(0) is a thread-safe glibc hint with no pointer arguments.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_allocator() {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_config::InferenceConfig;
    use crate::worker::AdmissionController;
    use crate::worker::admission::AdmissionLimits;
    use crate::worker::protocol::WorkerRequest;
    use crate::worker::worker_runtime::now_ms;

    fn queued_rerank(config: &InferenceConfig, deadline_ms: u64) -> (QueuedConnection, UnixStream) {
        let (stream, peer) = UnixStream::pair().unwrap();
        let request = WorkerRequest::new(
            config,
            WorkerCommand::Rerank {
                root_id: "test-root".into(),
                query: "query".into(),
                documents: vec!["doc".into()],
                deadline_ms,
            },
        );
        let ticket = AdmissionController::default().try_admit(1, 8).unwrap();
        (QueuedConnection::new(request, stream, ticket), peer)
    }

    mod queue_pressure;

    fn test_lane(config: InferenceConfig) -> RerankLane {
        RerankLane::new(config, &WorkerWake::open().unwrap()).unwrap()
    }

    #[test]
    fn warming_loads_an_idle_reranker_but_not_a_failed_one() {
        let config = InferenceConfig {
            rerank_model_dir: Some("/models/reranker".into()),
            ..InferenceConfig::default()
        };
        let mut lane = test_lane(config);
        let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        lane.executor_send = send;
        lane.loading = false;
        let now = Instant::now();
        lane.record_load_failure("rerank_unavailable: out of memory".into(), now);
        lane.warm(now + std::time::Duration::from_secs(3600));
        assert!(commands.try_recv().is_err());

        lane.load_error = None;
        lane.warm(now);
        lane.warm(now);
        assert!(matches!(
            commands.try_recv(),
            Ok(RerankExecutorCommand::Load(_))
        ));
        assert!(commands.try_recv().is_err());
        assert_eq!(lane.last_used, Some(now));
    }

    #[test]
    fn queued_rerank_triggers_exactly_one_load() {
        let config = InferenceConfig::default();
        let mut lane = test_lane(config.clone());
        let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        lane.executor_receive = receive;
        lane.executor_send = send;

        let (item, _peer) = queued_rerank(&config, now_ms() + 10_000);
        lane.enqueue(item);
        lane.poll();

        assert!(lane.loading);
        assert!(matches!(
            commands.try_recv(),
            Ok(RerankExecutorCommand::Load(_))
        ));
        assert!(commands.try_recv().is_err());
        drop(events);
    }

    #[test]
    fn rerank_load_failure_sets_error_without_marking_loaded() {
        let config = InferenceConfig::default();
        let mut lane = test_lane(config.clone());
        let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (send, _commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        lane.executor_receive = receive;
        lane.executor_send = send;

        events
            .send(RerankExecutorEvent::Loaded(Err(
                "rerank_unavailable: no reranker".into(),
            )))
            .unwrap();
        lane.pump(Instant::now());

        let status = lane.status_fields();
        assert!(!status.loaded);
        assert_eq!(
            status.error.as_deref(),
            Some("rerank_unavailable: no reranker")
        );
    }

    #[test]
    fn rerank_executor_marks_dispatch_before_its_terminal_reply() {
        let config = InferenceConfig::default();
        let wake = WorkerWake::open().unwrap();
        let mut lane = RerankLane::new(config.clone(), &wake).unwrap();
        let (events, receive) = wake.channel(EXECUTOR_CHANNEL_CAPACITY);
        let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        lane.executor_receive = receive;
        lane.executor_send = send;
        lane.loaded = true;
        let (item, mut peer) = queued_rerank(&config, u64::MAX);
        lane.enqueue(item);
        assert!(lane.poll());
        lane.shutdown();
        // The executor has no model, so it finishes with a terminal error.
        rerank_inference_loop(commands, &events);
        assert!(lane.pump(Instant::now()));
        assert!(!lane.active);
        let deadline = Instant::now() + std::time::Duration::from_millis(500);
        assert!(matches!(
            protocol::read_reply_with_deadline(&mut peer, deadline).unwrap(),
            WorkerReply::Executing
        ));
        assert!(matches!(
            protocol::read_reply_with_deadline(&mut peer, deadline).unwrap(),
            WorkerReply::Error { message } if message.contains("engine unavailable")
        ));
    }

    #[test]
    fn completed_rerank_event_writes_scores_reply() {
        let config = InferenceConfig::default();
        let mut lane = test_lane(config.clone());
        let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (send, _commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        lane.executor_receive = receive;
        lane.executor_send = send;

        let (item, mut peer) = queued_rerank(&config, now_ms() + 10_000);
        let inflight = AdmissionController::default()
            .try_admit(1, 8)
            .unwrap()
            .begin();
        events
            .send(RerankExecutorEvent::Completed(Box::new(CompletedRerank {
                request: item.request,
                stream: item.stream,
                inflight,
                result: Ok(vec![0.5, 0.75]),
            })))
            .unwrap();
        lane.pump(Instant::now());

        let deadline = Instant::now() + std::time::Duration::from_millis(500);
        match protocol::read_reply_with_deadline(&mut peer, deadline).unwrap() {
            WorkerReply::Scores { values } => assert_eq!(values, vec![0.5, 0.75]),
            other => panic!("expected Scores reply, got {other:?}"),
        }
    }

    fn rerank_command(deadline_ms: u64) -> WorkerCommand {
        WorkerCommand::Rerank {
            root_id: "test-root".into(),
            query: "query".into(),
            documents: vec!["doc".into()],
            deadline_ms,
        }
    }

    #[test]
    fn admit_on_handshake_mismatch_replies_with_error() {
        let config = InferenceConfig::default();
        let mut lane = test_lane(config.clone());
        let handshake = protocol::Handshake::for_config(&config);
        let admission = AdmissionController::default();
        let (stream, mut peer) = UnixStream::pair().unwrap();

        lane.admit(
            &handshake,
            &admission,
            false,
            rerank_command(now_ms() + 10_000),
            stream,
        );

        let deadline = Instant::now() + std::time::Duration::from_millis(500);
        match protocol::read_reply_with_deadline(&mut peer, deadline).unwrap() {
            WorkerReply::Error { message } => assert!(message.contains("handshake_mismatch")),
            other => panic!("expected Error reply, got {other:?}"),
        }
    }

    #[test]
    fn admit_on_admission_rejection_replies_with_error() {
        let config = InferenceConfig::default();
        let mut lane = test_lane(config.clone());
        let handshake = protocol::Handshake::for_config(&config);
        let admission = AdmissionController::new(AdmissionLimits {
            max_admitted: 1,
            max_raw_input_bytes: 4,
            max_inputs: 8,
        });
        let (stream, mut peer) = UnixStream::pair().unwrap();

        lane.admit(
            &handshake,
            &admission,
            true,
            rerank_command(now_ms() + 10_000),
            stream,
        );

        let deadline = Instant::now() + std::time::Duration::from_millis(500);
        match protocol::read_reply_with_deadline(&mut peer, deadline).unwrap() {
            WorkerReply::Error { message } => assert!(message.contains("semantic_admission")),
            other => panic!("expected Error reply, got {other:?}"),
        }
    }

    #[test]
    fn admit_while_unloaded_replies_loading_and_starts_exactly_one_load() {
        let config = InferenceConfig::default();
        let mut lane = test_lane(config.clone());
        let (_events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        lane.executor_receive = receive;
        lane.executor_send = send;
        let handshake = protocol::Handshake::for_config(&config);
        let admission = AdmissionController::default();
        let (stream, mut peer) = UnixStream::pair().unwrap();

        lane.admit(
            &handshake,
            &admission,
            true,
            rerank_command(now_ms() + 10_000),
            stream,
        );

        assert!(lane.loading);
        assert!(matches!(
            commands.try_recv(),
            Ok(RerankExecutorCommand::Load(_))
        ));
        assert!(commands.try_recv().is_err());

        let deadline = Instant::now() + std::time::Duration::from_millis(500);
        match protocol::read_reply_with_deadline(&mut peer, deadline).unwrap() {
            WorkerReply::Error { message } => assert!(message.contains("rerank_loading")),
            other => panic!("expected Error reply, got {other:?}"),
        }
    }

    #[test]
    fn expired_rerank_gets_a_timeout_without_starting_a_loader() {
        let config = InferenceConfig::default();
        let mut lane = test_lane(config.clone());
        let handshake = protocol::Handshake::for_config(&config);
        let admission = AdmissionController::default();
        let (stream, mut peer) = UnixStream::pair().unwrap();

        lane.admit(&handshake, &admission, true, rerank_command(1), stream);

        let deadline = Instant::now() + std::time::Duration::from_millis(500);
        assert!(matches!(
            protocol::read_reply_with_deadline(&mut peer, deadline).unwrap(),
            WorkerReply::Error { message } if message.starts_with("semantic_timeout:")
        ));
        assert!(lane.is_idle_unloaded());
        assert_eq!(admission.counts(), (0, 0, 0));
    }

    #[test]
    fn disconnected_executor_events_channel_fails_load_and_drains_queue() {
        let config = InferenceConfig::default();
        let mut lane = test_lane(config.clone());
        let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (send, _commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        lane.executor_receive = receive;
        lane.executor_send = send;
        lane.active = true;
        lane.loaded = true;

        let (queued, mut queued_peer) = queued_rerank(&config, now_ms() + 10_000);
        lane.enqueue(queued);
        drop(events);

        assert!(lane.pump(Instant::now()));
        assert!(!lane.active);
        assert!(!lane.loaded);
        let error = lane.load_error.as_deref().unwrap();
        assert!(error.contains("rerank_unavailable: rerank executor exited"));
        assert!(lane.queue.is_empty());

        let deadline = Instant::now() + std::time::Duration::from_millis(500);
        match protocol::read_reply_with_deadline(&mut queued_peer, deadline).unwrap() {
            WorkerReply::Error { message } => {
                assert!(message.contains("rerank_unavailable: rerank executor exited"))
            }
            other => panic!("expected Error reply, got {other:?}"),
        }

        // A later admit sees the recorded failure and gets an error reply too.
        let handshake = protocol::Handshake::for_config(&config);
        let admission = AdmissionController::default();
        let (stream, mut peer) = UnixStream::pair().unwrap();
        lane.admit(
            &handshake,
            &admission,
            true,
            rerank_command(now_ms() + 10_000),
            stream,
        );
        match protocol::read_reply_with_deadline(&mut peer, deadline).unwrap() {
            WorkerReply::Error { message } => {
                assert!(message.contains("rerank_unavailable: rerank executor exited"))
            }
            other => panic!("expected Error reply, got {other:?}"),
        }
    }

    #[test]
    fn admit_during_retry_cooldown_replies_with_recorded_load_error() {
        let config = InferenceConfig::default();
        let mut lane = test_lane(config.clone());
        let (_events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        lane.executor_receive = receive;
        lane.executor_send = send;
        lane.record_load_failure(
            "rerank_unavailable: no reranker configured".into(),
            Instant::now(),
        );

        let handshake = protocol::Handshake::for_config(&config);
        let admission = AdmissionController::default();
        let (stream, mut peer) = UnixStream::pair().unwrap();

        lane.admit(
            &handshake,
            &admission,
            true,
            rerank_command(now_ms() + 10_000),
            stream,
        );

        // Still in cooldown, so no new load should have been started.
        assert!(!lane.loading);
        assert!(commands.try_recv().is_err());

        let deadline = Instant::now() + std::time::Duration::from_millis(500);
        match protocol::read_reply_with_deadline(&mut peer, deadline).unwrap() {
            WorkerReply::Error { message } => {
                assert_eq!(message, "rerank_unavailable: no reranker configured")
            }
            other => panic!("expected Error reply, got {other:?}"),
        }
    }

    #[test]
    fn idle_unload_targets_only_the_rerank_lane() {
        let config = InferenceConfig {
            idle_unload_seconds: Some(600),
            ..InferenceConfig::default()
        };
        let mut lane = test_lane(config.clone());
        let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        lane.executor_receive = receive;
        lane.executor_send = send;

        events.send(RerankExecutorEvent::Loaded(Ok(()))).unwrap();
        lane.pump(Instant::now());
        assert!(lane.loaded);
        lane.last_used = Some(Instant::now() - std::time::Duration::from_secs(600));
        lane.unload_idle();

        assert!(!lane.loaded);
        assert!(matches!(
            commands.try_recv(),
            Ok(RerankExecutorCommand::Unload)
        ));
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn reranker_stays_resident_without_idle_unload() {
        let config = InferenceConfig::default();
        let mut lane = test_lane(config);
        let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        lane.executor_receive = receive;
        lane.executor_send = send;

        events.send(RerankExecutorEvent::Loaded(Ok(()))).unwrap();
        lane.pump(Instant::now());
        lane.last_used = Some(Instant::now() - std::time::Duration::from_secs(24 * 60 * 60));
        lane.unload_idle();

        assert!(lane.loaded);
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn full_executor_channel_sheds_rerank_and_counts_drop() {
        let config = InferenceConfig::default();
        let mut lane = test_lane(config.clone());
        let (_events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (send, _commands) = mpsc::sync_channel(0);
        lane.executor_receive = receive;
        lane.executor_send = send;
        lane.loaded = true;

        let (item, mut peer) = queued_rerank(&config, now_ms() + 10_000);
        lane.enqueue(item);
        lane.poll();

        assert!(!lane.active);
        assert_eq!(lane.dropped_commands, 1);
        let deadline = Instant::now() + std::time::Duration::from_millis(500);
        match protocol::read_reply_with_deadline(&mut peer, deadline).unwrap() {
            WorkerReply::Error { message } => assert!(message.contains("queue full")),
            other => panic!("expected Error reply, got {other:?}"),
        }
    }
}
