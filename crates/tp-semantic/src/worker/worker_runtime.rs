//! The worker process's socket runtime: admission, fair scheduling, model
//! residency, and the inference executor thread.

use super::admission::{self, AdmissionController, AdmissionTicket};
use super::engine::{Engine, open_engine};
use super::lease::WorkerSocket;
use super::load_retry::LoadRetry;
use super::protocol::{self, Handshake, WorkerCommand, WorkerReply, WorkerRequest, write_reply};
use super::rerank_executor::RerankLane;
use super::scheduler::{self, FairScheduler, RequestClass};
use super::status::{WorkerState, WorkerStatus};
use crate::{
    Embedding, VerifiedAssetDigests, runtime_config::InferenceConfig,
    semantic_error::SemanticContext,
};
use crossbeam_utils::CachePadded;
use std::{
    collections::HashSet,
    io::ErrorKind,
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tp_kernel::coded_error::{CodedContext, format_chain};

const ACCEPT_SLEEP: Duration = Duration::from_millis(5);
const FRAME_READ_TIMEOUT: Duration = Duration::from_millis(25);
const FRAME_READ_DEADLINE: Duration = Duration::from_millis(500);
const MAX_FRAME_READERS: usize = 64;
/// Bounded executor command/event queue depth (at most one active batch plus lifecycle control).
const EXECUTOR_CHANNEL_CAPACITY: usize = 8;

pub(super) struct QueuedConnection {
    pub(super) request: protocol::WorkerRequest,
    pub(super) stream: UnixStream,
    pub(super) ticket: AdmissionTicket,
}

impl scheduler::RootIdent for QueuedConnection {
    fn root_id(&self) -> &str {
        match &self.request.command {
            WorkerCommand::Embed { root_id, .. } => root_id,
            WorkerCommand::Rerank { root_id, .. } => root_id,
            WorkerCommand::Status | WorkerCommand::Stop => "",
        }
    }
}

/// Lifecycle state of the embedding executor lane.
/// Makes impossible combinations (loading while loaded, executing while unloaded)
/// unrepresentable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EmbedLaneState {
    Unloaded,
    Loading,
    Idle,
    Executing,
}

impl EmbedLaneState {
    fn is_loaded(self) -> bool {
        matches!(self, Self::Idle | Self::Executing)
    }

    fn is_executing(self) -> bool {
        matches!(self, Self::Executing)
    }

    fn can_dispatch(self) -> bool {
        matches!(self, Self::Unloaded | Self::Idle)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WorkerLifecycle {
    Running,
    Stopping,
}

pub(super) struct WorkerRuntime {
    config: InferenceConfig,
    cache: PathBuf,
    handshake: Handshake,
    admission: AdmissionController,
    scheduler: FairScheduler<QueuedConnection>,
    background_roots: HashSet<String>,
    last_used: Option<Instant>,
    last_activity: Instant,
    embed_state: EmbedLaneState,
    load_error: Option<String>,
    load_retry: LoadRetry,
    dropped_commands: u64,
    executor_send: SyncSender<ExecutorCommand>,
    executor_receive: Receiver<ExecutorEvent>,
    rerank_lane: RerankLane,
    lifecycle: WorkerLifecycle,
}

pub(super) struct RunningConnection {
    pub(super) request: protocol::WorkerRequest,
    pub(super) stream: UnixStream,
    pub(super) inflight: admission::InflightTicket,
}

enum ExecutorCommand {
    Load {
        config: InferenceConfig,
        cache: PathBuf,
    },
    Execute(RunningConnection),
    Unload,
    Shutdown,
}

struct CompletedEmbed {
    request: protocol::WorkerRequest,
    stream: UnixStream,
    inflight: admission::InflightTicket,
    result: Result<Vec<Embedding>, String>,
}

enum ExecutorEvent {
    Loaded(Result<(), String>),
    Completed(Box<CompletedEmbed>),
    Unloaded,
}

impl WorkerRuntime {
    pub(super) fn new(
        config: InferenceConfig,
        cache: PathBuf,
        handshake: Handshake,
    ) -> crate::semantic_error::Result<Self> {
        let (executor_send, executor_commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (executor_events, executor_receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        thread::Builder::new()
            .name("semantic-inference".into())
            .spawn(move || inference_loop(executor_commands, &executor_events))
            .with_coded_context(|| coded!(SemanticWorker, "start semantic inference thread"))?;
        let rerank_lane = RerankLane::new(config.clone())?;
        Ok(Self {
            config,
            cache,
            handshake,
            admission: AdmissionController::default(),
            scheduler: FairScheduler::default(),
            background_roots: HashSet::new(),
            last_used: None,
            last_activity: Instant::now(),
            embed_state: EmbedLaneState::Unloaded,
            load_error: None,
            load_retry: LoadRetry::default(),
            dropped_commands: 0,
            executor_send,
            executor_receive,
            rerank_lane,
            lifecycle: WorkerLifecycle::Running,
        })
    }

    fn is_running(&self) -> bool {
        self.lifecycle == WorkerLifecycle::Running
    }

    pub(super) fn run(&mut self, socket: &WorkerSocket) -> crate::semantic_error::Result<()> {
        let (parsed_send, parsed_receive) = mpsc::sync_channel(MAX_FRAME_READERS);
        let frame_readers = Arc::new(CachePadded::new(AtomicUsize::new(0)));
        let dropped_frames = Arc::new(CachePadded::new(AtomicU64::new(0)));
        while self.is_running() {
            let mut did_work = false;
            while let Ok((stream, request)) = parsed_receive.try_recv() {
                did_work = true;
                self.handle_request(stream, request);
            }
            match socket.accept() {
                Ok((stream, _)) => {
                    did_work = true;
                    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
                    stream.set_read_timeout(Some(FRAME_READ_TIMEOUT))?;
                    if frame_readers
                        .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                            (count < MAX_FRAME_READERS).then_some(count + 1)
                        })
                        .is_err()
                    {
                        let mut stream = stream;
                        let _ = write_reply(
                            &mut stream,
                            &WorkerReply::Error {
                                message: "semantic_admission: too many frame readers".into(),
                            },
                        );
                    } else {
                        let parsed_send = parsed_send.clone();
                        let frame_readers = Arc::clone(&frame_readers);
                        let dropped_frames = Arc::clone(&dropped_frames);
                        thread::spawn(move || {
                            let mut stream = stream;
                            let request = protocol::read_request_with_deadline(
                                &mut stream,
                                Instant::now() + FRAME_READ_DEADLINE,
                            )
                            .map_err(|error| format!("protocol: {}", format_chain(&error)));
                            if let Err(TrySendError::Full((mut stream, _))) =
                                parsed_send.try_send((stream, request))
                            {
                                dropped_frames.fetch_add(1, Ordering::Relaxed);
                                let _ = write_reply(
                                    &mut stream,
                                    &WorkerReply::Error {
                                        message: "semantic_admission: frame queue full".into(),
                                    },
                                );
                            }
                            frame_readers.fetch_sub(1, Ordering::AcqRel);
                        });
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error).context("accept semantic worker request"),
            }
            self.poll_executor();
            if self.rerank_lane.pump(Instant::now()) {
                self.last_activity = Instant::now();
                did_work = true;
            }
            if self.is_running()
                && self.embed_state.can_dispatch()
                && let Some(item) = self.scheduler.pop()
            {
                did_work = true;
                self.process(item);
            }
            if self.is_running() {
                did_work = self.rerank_lane.poll() || did_work;
            }
            self.unload_idle();
            self.rerank_lane.unload_idle();
            if self.should_idle_exit(Instant::now()) {
                self.lifecycle = WorkerLifecycle::Stopping;
            }
            if !did_work {
                thread::sleep(ACCEPT_SLEEP);
            }
        }
        let _ = self.executor_send.try_send(ExecutorCommand::Shutdown);
        self.rerank_lane.shutdown();
        Ok(())
    }

    fn handle_request(&mut self, mut stream: UnixStream, request: Result<WorkerRequest, String>) {
        let request = match request {
            Ok(request) => request,
            Err(error) => {
                refuse(&mut stream, format!("protocol: {error}"));
                return;
            }
        };
        let handshake_match = request.handshake == self.handshake;
        if !matches!(request.command, WorkerCommand::Status) {
            self.last_activity = Instant::now();
        }
        match request.command {
            WorkerCommand::Status => {
                let _ = write_reply(
                    &mut stream,
                    &WorkerReply::Status(Box::new(self.status(handshake_match))),
                );
            }
            WorkerCommand::Stop => {
                // The socket and private cache authenticate this control operation;
                // accepting it across config changes prevents orphaning a lease.
                let _ = write_reply(
                    &mut stream,
                    &WorkerReply::Status(Box::new(WorkerStatus::not_running(&self.config))),
                );
                self.lifecycle = WorkerLifecycle::Stopping;
            }
            WorkerCommand::Embed {
                class,
                root_id,
                texts,
                deadline_ms,
            } => {
                if !handshake_match {
                    refuse(
                        &mut stream,
                        "handshake_mismatch: protocol, build, config, or model changed".into(),
                    );
                    return;
                }
                if class == RequestClass::Background && self.background_roots.contains(&root_id) {
                    refuse(
                        &mut stream,
                        "semantic_root_busy: one outstanding batch per root".into(),
                    );
                    return;
                }
                // A batch that cannot run must not fill the queue and hide the cause.
                if !self.embed_state.is_loaded()
                    && !self.load_retry.is_ready(Instant::now())
                    && let Some(error) = &self.load_error
                {
                    refuse(&mut stream, error.clone());
                    return;
                }
                let bytes = protocol::raw_input_bytes(&texts);
                let ticket = match self.admission.try_admit(texts.len(), bytes) {
                    Ok(ticket) => ticket,
                    Err(error) => {
                        refuse(&mut stream, error.to_string());
                        return;
                    }
                };
                if class == RequestClass::Background {
                    self.background_roots.insert(root_id.clone());
                }
                let queued = QueuedConnection {
                    request: WorkerRequest {
                        handshake: self.handshake.clone(),
                        command: WorkerCommand::Embed {
                            class,
                            root_id,
                            texts,
                            deadline_ms,
                        },
                    },
                    stream,
                    ticket,
                };
                self.scheduler.push(class, queued);
            }
            command @ WorkerCommand::Rerank { .. } => {
                self.rerank_lane.admit(
                    &self.handshake,
                    &self.admission,
                    handshake_match,
                    command,
                    stream,
                );
            }
        }
    }

    fn process(&mut self, item: QueuedConnection) {
        self.process_at(item, Instant::now());
    }

    fn process_at(&mut self, mut item: QueuedConnection, now: Instant) {
        let command = match &item.request.command {
            WorkerCommand::Embed {
                class,
                root_id,
                deadline_ms,
                ..
            } => (root_id.clone(), *deadline_ms, *class),
            _ => return,
        };
        let (root_id, deadline_ms, class) = command;
        if now_ms() >= deadline_ms {
            if let WorkerCommand::Embed {
                class: RequestClass::Background,
                ..
            } = item.request.command
            {
                self.background_roots.remove(&root_id);
            }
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
            if let WorkerCommand::Embed {
                class: RequestClass::Background,
                ..
            } = item.request.command
            {
                self.background_roots.remove(&root_id);
            }
            return;
        }
        match self.embed_state {
            EmbedLaneState::Unloaded => {
                self.start_loader(now);
                self.scheduler.push(class, item);
                return;
            }
            EmbedLaneState::Loading => {
                self.scheduler.push(class, item);
                return;
            }
            EmbedLaneState::Idle | EmbedLaneState::Executing => {}
        }
        let inflight = item.ticket.begin();
        let connection = RunningConnection {
            request: item.request,
            stream: item.stream,
            inflight,
        };
        self.embed_state = EmbedLaneState::Executing;
        match self
            .executor_send
            .try_send(ExecutorCommand::Execute(connection))
        {
            Ok(()) => {}
            Err(TrySendError::Full(ExecutorCommand::Execute(mut connection))) => {
                self.embed_state = EmbedLaneState::Idle;
                self.dropped_commands += 1;
                if class == RequestClass::Background {
                    self.background_roots.remove(&root_id);
                }
                let _ = write_reply(
                    &mut connection.stream,
                    &WorkerReply::Error {
                        message: "semantic_worker: inference executor queue full".into(),
                    },
                );
            }
            Err(TrySendError::Disconnected(ExecutorCommand::Execute(mut connection))) => {
                self.embed_state = EmbedLaneState::Idle;
                if class == RequestClass::Background {
                    self.background_roots.remove(&root_id);
                }
                let _ = write_reply(
                    &mut connection.stream,
                    &WorkerReply::Error {
                        message: "semantic_worker: inference executor exited".into(),
                    },
                );
            }
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.embed_state = EmbedLaneState::Idle;
                if class == RequestClass::Background {
                    self.background_roots.remove(&root_id);
                }
            }
        }
    }

    /// Unloads the embedder after the configured idle period; without one it
    /// stays resident.
    fn unload_idle(&mut self) {
        let Some(idle_unload) = self.config.idle_unload() else {
            return;
        };
        if self.scheduler.pending() != 0 || self.embed_state != EmbedLaneState::Idle {
            return;
        }
        if self
            .last_used
            .is_some_and(|used| used.elapsed() >= idle_unload)
        {
            match self.executor_send.try_send(ExecutorCommand::Unload) {
                Ok(()) | Err(TrySendError::Disconnected(_)) => {
                    self.embed_state = EmbedLaneState::Unloaded;
                    self.last_used = None;
                }
                Err(TrySendError::Full(_)) => {
                    self.dropped_commands += 1;
                }
            }
        }
    }

    /// Exits the worker process after sustained idleness once both lanes have
    /// unloaded, releasing CUDA/ORT/glibc host allocations back to the OS.
    fn should_idle_exit(&self, now: Instant) -> bool {
        let Some(idle_unload) = self.config.idle_unload() else {
            return false;
        };
        if self.embed_state != EmbedLaneState::Unloaded
            || self.scheduler.pending() != 0
            || !self.rerank_lane.is_idle_unloaded()
        {
            return false;
        }
        now.saturating_duration_since(self.last_activity) >= idle_unload.saturating_mul(2)
    }

    /// Starts loading a configured embedder on the executor thread so the first
    /// query need not pay for a cold start within its 500 ms deadline.
    pub(super) fn start_eager_load(&mut self, now: Instant) {
        if self.config.model_dir.is_some() && self.embed_state == EmbedLaneState::Unloaded {
            self.start_loader(now);
        }
    }

    fn start_loader(&mut self, now: Instant) {
        self.embed_state = EmbedLaneState::Loading;
        match self.executor_send.try_send(ExecutorCommand::Load {
            config: self.config.clone(),
            cache: self.cache.clone(),
        }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.embed_state = EmbedLaneState::Unloaded;
                self.dropped_commands += 1;
            }
            Err(TrySendError::Disconnected(_)) => {
                self.record_load_failure("semantic_worker: model loader exited".into(), now);
            }
        }
    }

    fn record_load_failure(&mut self, error: String, now: Instant) {
        self.embed_state = EmbedLaneState::Unloaded;
        self.load_error = Some(error);
        self.load_retry.failed(now);
    }

    fn poll_executor(&mut self) {
        loop {
            match self.executor_receive.try_recv() {
                Ok(ExecutorEvent::Loaded(Ok(()))) => {
                    self.embed_state = EmbedLaneState::Idle;
                    self.load_retry.succeeded();
                    self.load_error = None;
                    let now = Instant::now();
                    self.last_used = Some(now);
                    self.last_activity = now;
                }
                Ok(ExecutorEvent::Loaded(Err(error))) => {
                    self.record_load_failure(error, Instant::now());
                }
                Ok(ExecutorEvent::Completed(completed)) => {
                    let CompletedEmbed {
                        request,
                        mut stream,
                        inflight,
                        result,
                    } = *completed;
                    if self.embed_state == EmbedLaneState::Executing {
                        self.embed_state = EmbedLaneState::Idle;
                    }
                    let now = Instant::now();
                    self.last_used = Some(now);
                    self.last_activity = now;
                    let (root_id, deadline_ms, class) = match request.command {
                        WorkerCommand::Embed {
                            root_id,
                            deadline_ms,
                            class,
                            ..
                        } => (root_id, deadline_ms, class),
                        WorkerCommand::Status
                        | WorkerCommand::Stop
                        | WorkerCommand::Rerank { .. } => (String::new(), 0, RequestClass::Query),
                    };
                    if class == RequestClass::Background {
                        self.background_roots.remove(&root_id);
                    }
                    if now_ms() < deadline_ms {
                        match result {
                            Ok(values) => {
                                let values = values
                                    .into_iter()
                                    .map(|value| {
                                        let boxed: Box<[f32]> = value.0;
                                        boxed.into_vec()
                                    })
                                    .collect();
                                let _ =
                                    write_reply(&mut stream, &WorkerReply::Embeddings { values });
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
                Ok(ExecutorEvent::Unloaded) => {
                    if self.embed_state.is_loaded() {
                        self.embed_state = EmbedLaneState::Unloaded;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // Nothing can load again in this process, so waiting work must not
                    // sit behind a load that never finishes.
                    if self.embed_state != EmbedLaneState::Unloaded {
                        let error = self
                            .load_error
                            .take()
                            .unwrap_or_else(|| "semantic_worker: inference executor exited".into());
                        self.record_load_failure(error, Instant::now());
                    }
                    break;
                }
            }
        }
    }

    fn status(&self, handshake_match: bool) -> WorkerStatus {
        let state = match self.embed_state {
            EmbedLaneState::Unloaded if self.load_error.is_some() => WorkerState::Failed,
            EmbedLaneState::Unloaded | EmbedLaneState::Loading => WorkerState::Loading,
            EmbedLaneState::Idle | EmbedLaneState::Executing => WorkerState::Ready,
        };
        let rerank = self.rerank_lane.status_fields();
        WorkerStatus {
            state,
            provider: self.config.provider.to_string(),
            gpu_uuid: self.config.gpu_uuid.clone(),
            pending: self.scheduler.pending() + usize::from(self.embed_state.is_executing()),
            loaded: self.embed_state.is_loaded(),
            config_fingerprint: self.handshake.config.clone(),
            model_fingerprint: self.handshake.model.clone(),
            handshake_match,
            error: self.load_error.clone(),
            rerank_loaded: rerank.loaded,
            rerank_gpu_uuid: rerank.gpu_uuid,
            rerank_error: rerank.error,
            rerank_pending: rerank.pending,
        }
    }
}

fn inference_loop(commands: Receiver<ExecutorCommand>, events: &SyncSender<ExecutorEvent>) {
    let mut engine: Option<Box<dyn Engine>> = None;
    // Lives as long as this thread, so a reload skips re-hashing unchanged assets.
    let mut digests = VerifiedAssetDigests::default();
    for command in commands {
        match command {
            ExecutorCommand::Load { config, cache } => {
                match open_engine(&config, &cache, &mut digests) {
                    Ok(opened) => {
                        engine = Some(opened);
                        let _ = events.send(ExecutorEvent::Loaded(Ok(())));
                    }
                    Err(error) => {
                        let _ = events.send(ExecutorEvent::Loaded(Err(format_chain(&error))));
                    }
                }
            }
            ExecutorCommand::Execute(connection) => {
                let RunningConnection {
                    request,
                    stream,
                    inflight,
                } = connection;
                let result = match (&mut engine, &request.command) {
                    (Some(engine), WorkerCommand::Embed { texts, .. }) => engine
                        .embed_batch(texts)
                        .map_err(|error| format_chain(&error)),
                    (None, _) => Err("semantic_worker: engine unavailable".into()),
                    (Some(_), _) => Err("semantic_worker: invalid inference command".into()),
                };
                let _ = events.send(ExecutorEvent::Completed(Box::new(CompletedEmbed {
                    request,
                    stream,
                    inflight,
                    result,
                })));
            }
            ExecutorCommand::Unload => {
                engine = None;
                trim_allocator();
                let _ = events.send(ExecutorEvent::Unloaded);
            }
            ExecutorCommand::Shutdown => break,
        }
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[expect(
    unsafe_code,
    reason = "glibc malloc_trim(0) hint after unloading embedding model"
)]
fn trim_allocator() {
    // SAFETY: malloc_trim(0) is a thread-safe glibc hint with no pointer arguments.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_allocator() {}

/// Answers one request with an error, best effort: the peer may have left.
fn refuse(stream: &mut UnixStream, message: String) {
    let _ = write_reply(stream, &WorkerReply::Error { message });
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    fn queued_query(config: &InferenceConfig) -> (QueuedConnection, UnixStream) {
        let (stream, peer) = UnixStream::pair().unwrap();
        let request = WorkerRequest::new(
            config,
            WorkerCommand::Embed {
                class: RequestClass::Query,
                root_id: "test-root".into(),
                texts: vec!["query".into()],
                deadline_ms: now_ms() + 10_000,
            },
        );
        let ticket = AdmissionController::default().try_admit(1, 5).unwrap();
        (
            QueuedConnection {
                request,
                stream,
                ticket,
            },
            peer,
        )
    }

    fn loaded_runtime(config: InferenceConfig) -> (WorkerRuntime, Receiver<ExecutorCommand>) {
        let handshake = Handshake::for_config(&config);
        let mut runtime = WorkerRuntime::new(config, PathBuf::new(), handshake).unwrap();
        let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        runtime.executor_receive = receive;
        runtime.executor_send = send;
        runtime.embed_state = EmbedLaneState::Loading;
        events.send(ExecutorEvent::Loaded(Ok(()))).unwrap();
        runtime.poll_executor();
        (runtime, commands)
    }

    #[test]
    fn loaded_model_stays_resident_without_idle_unload() {
        let (mut runtime, commands) = loaded_runtime(InferenceConfig::default());
        runtime.last_used = Some(Instant::now() - Duration::from_secs(24 * 60 * 60));
        runtime.unload_idle();
        assert_eq!(runtime.embed_state, EmbedLaneState::Idle);
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn loaded_model_unloads_without_a_completed_query() {
        let (mut runtime, commands) = loaded_runtime(InferenceConfig {
            idle_unload_seconds: Some(600),
            ..InferenceConfig::default()
        });
        assert!(runtime.last_used.is_some());
        runtime.last_used = Some(Instant::now() - Duration::from_secs(600));
        runtime.unload_idle();
        assert_eq!(runtime.embed_state, EmbedLaneState::Unloaded);
        assert!(matches!(commands.try_recv(), Ok(ExecutorCommand::Unload)));
        assert!(!runtime.should_idle_exit(Instant::now()));
        runtime.last_activity = Instant::now() - Duration::from_secs(1200);
        assert!(runtime.should_idle_exit(Instant::now()));
    }

    #[test]
    fn startup_loads_a_configured_embedder_once_without_a_request() {
        let unconfigured = InferenceConfig::default();
        let handshake = Handshake::for_config(&unconfigured);
        let mut runtime = WorkerRuntime::new(unconfigured, PathBuf::new(), handshake).unwrap();
        let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        runtime.executor_send = send;
        runtime.start_eager_load(Instant::now());
        assert_eq!(runtime.embed_state, EmbedLaneState::Unloaded);
        assert!(commands.try_recv().is_err());

        let config = InferenceConfig {
            model_dir: Some("/models/embedder".into()),
            ..InferenceConfig::default()
        };
        let handshake = Handshake::for_config(&config);
        let mut runtime = WorkerRuntime::new(config, PathBuf::new(), handshake).unwrap();
        let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        runtime.executor_send = send;
        runtime.start_eager_load(Instant::now());
        runtime.start_eager_load(Instant::now());
        assert_eq!(runtime.embed_state, EmbedLaneState::Loading);
        assert!(matches!(
            commands.try_recv(),
            Ok(ExecutorCommand::Load { .. })
        ));
        assert!(commands.try_recv().is_err());
        assert_eq!(runtime.status(true).state, WorkerState::Loading);
    }

    #[test]
    fn failed_gpu_load_retries_after_cooldown_without_a_retry_storm() {
        let config = InferenceConfig::default();
        let handshake = Handshake::for_config(&config);
        let mut runtime = WorkerRuntime::new(config.clone(), PathBuf::new(), handshake).unwrap();
        let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        runtime.executor_receive = receive;
        runtime.executor_send = send;
        runtime.embed_state = EmbedLaneState::Loading;

        events
            .send(ExecutorEvent::Loaded(
                Err("cuda_unavailable: no GPU".into()),
            ))
            .unwrap();
        runtime.poll_executor();
        let status = runtime.status(true);
        assert_eq!(status.error.as_deref(), Some("cuda_unavailable: no GPU"));
        assert!(!status.loaded);
        let retry_at = runtime.load_retry.retry_at().unwrap();

        let (item, _peer) = queued_query(&config);
        runtime.process_at(item, retry_at - Duration::from_nanos(1));
        assert!(commands.try_recv().is_err());

        let (item, _peer) = queued_query(&config);
        runtime.process_at(item, retry_at);
        assert_eq!(runtime.embed_state, EmbedLaneState::Loading);
        assert!(matches!(
            commands.try_recv(),
            Ok(ExecutorCommand::Load { .. })
        ));
        assert!(commands.try_recv().is_err());

        let (item, _peer) = queued_query(&config);
        runtime.process_at(item, retry_at);
        assert!(commands.try_recv().is_err());

        events.send(ExecutorEvent::Loaded(Ok(()))).unwrap();
        runtime.poll_executor();
        let status = runtime.status(true);
        assert!(status.loaded);
        assert!(status.error.is_none());
    }

    #[test]
    fn requests_after_a_failed_load_get_its_cause_without_filling_the_queue() {
        let config = InferenceConfig::default();
        let handshake = Handshake::for_config(&config);
        let mut runtime = WorkerRuntime::new(config.clone(), PathBuf::new(), handshake).unwrap();
        // Repeated failures reach the longest cooldown, so a slow machine cannot outlast it.
        for _ in 0..8 {
            runtime.record_load_failure("semantic_unavailable: no library".into(), Instant::now());
        }
        assert_eq!(runtime.status(true).state, WorkerState::Failed);
        for _ in 0..admission::MAX_ADMITTED + 1 {
            let (item, mut peer) = queued_query(&config);
            runtime.handle_request(item.stream, Ok(item.request));
            let reply =
                protocol::read_reply_with_deadline(&mut peer, Instant::now() + FRAME_READ_DEADLINE)
                    .unwrap();
            assert!(matches!(
                reply,
                WorkerReply::Error { message } if message == "semantic_unavailable: no library"
            ));
        }
        assert_eq!(runtime.status(true).pending, 0);
    }

    #[test]
    fn a_dead_executor_ends_the_loading_state() {
        let config = InferenceConfig::default();
        let handshake = Handshake::for_config(&config);
        let mut runtime = WorkerRuntime::new(config, PathBuf::new(), handshake).unwrap();
        let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        runtime.executor_receive = receive;
        runtime.embed_state = EmbedLaneState::Loading;
        drop(events);
        runtime.poll_executor();
        let status = runtime.status(true);
        assert_eq!(status.state, WorkerState::Failed);
        assert_eq!(
            status.error.as_deref(),
            Some("semantic_worker: inference executor exited")
        );
    }

    #[test]
    fn embed_lane_state_tracks_execution_and_ignores_stale_unload_while_loading() {
        let config = InferenceConfig::default();
        let (mut runtime, commands) = loaded_runtime(config.clone());
        let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        runtime.executor_receive = receive;

        let (item, _peer) = queued_query(&config);
        runtime.process_at(item, Instant::now());
        assert_eq!(runtime.embed_state, EmbedLaneState::Executing);
        assert_eq!(runtime.status(true).pending, 1);
        assert!(!runtime.embed_state.can_dispatch());

        let Ok(ExecutorCommand::Execute(running)) = commands.try_recv() else {
            panic!("expected Execute command");
        };
        let mut raw = vec![0.0_f32; crate::DIMENSIONS];
        raw[0] = 1.0;
        let embedding = Embedding::from_values(&raw).unwrap();
        events
            .send(ExecutorEvent::Completed(Box::new(CompletedEmbed {
                request: running.request,
                stream: running.stream,
                inflight: running.inflight,
                result: Ok(vec![embedding]),
            })))
            .unwrap();
        runtime.poll_executor();
        assert_eq!(runtime.embed_state, EmbedLaneState::Idle);
        assert_eq!(runtime.status(true).pending, 0);

        runtime.embed_state = EmbedLaneState::Loading;
        events.send(ExecutorEvent::Unloaded).unwrap();
        runtime.poll_executor();
        assert_eq!(runtime.embed_state, EmbedLaneState::Loading);
    }

    #[test]
    fn full_executor_channel_sheds_embed_and_counts_drop() {
        let config = InferenceConfig::default();
        let (mut runtime, _commands) = loaded_runtime(config.clone());
        let (send, _blocked) = mpsc::sync_channel(0);
        runtime.executor_send = send;

        let (item, mut peer) = queued_query(&config);
        runtime.process_at(item, Instant::now());

        assert_eq!(runtime.embed_state, EmbedLaneState::Idle);
        assert_eq!(runtime.dropped_commands, 1);
        let deadline = Instant::now() + Duration::from_millis(500);
        match protocol::read_reply_with_deadline(&mut peer, deadline).unwrap() {
            WorkerReply::Error { message } => assert!(message.contains("queue full")),
            other => panic!("expected Error reply, got {other:?}"),
        }
    }
}
