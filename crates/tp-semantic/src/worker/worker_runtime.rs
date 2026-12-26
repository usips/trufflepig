//! The worker process's socket runtime: admission, fair scheduling, model
//! residency, and the inference executor thread.
pub(super) mod worker_wake;

use self::worker_wake::{EventSender, WorkerWake};
use super::admission::{self, AdmissionController, AdmissionTicket};
use super::engine::{Engine, open_engine};
use super::lease::WorkerSocket;
use super::load_retry::LoadRetry;
use super::protocol::{self, Handshake, WorkerCommand, WorkerReply, WorkerRequest};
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
    io::{self, ErrorKind, Write},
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
use tp_runtime::query_deadline::peer_closed;

const REPLY_LIMIT: Duration = Duration::from_millis(20);
const FRAME_READ_TIMEOUT: Duration = Duration::from_millis(25);
const FRAME_READ_DEADLINE: Duration = Duration::from_millis(500);
const MAX_FRAME_READERS: usize = 64;
/// Bounded executor command/event queue depth (at most one active batch plus lifecycle control).
const EXECUTOR_CHANNEL_CAPACITY: usize = 8;

pub(super) struct QueuedConnection {
    pub(super) request: protocol::WorkerRequest,
    pub(super) stream: UnixStream,
    ticket: AdmissionTicket,
    dispatch_deadline_ms: u64,
}

impl QueuedConnection {
    pub(super) fn new(request: WorkerRequest, stream: UnixStream, ticket: AdmissionTicket) -> Self {
        let dispatch_deadline_ms = match request.command {
            WorkerCommand::Embed {
                class: RequestClass::Background,
                deadline_ms,
                ..
            } => deadline_ms,
            WorkerCommand::Embed { deadline_ms, .. }
            | WorkerCommand::Rerank { deadline_ms, .. } => {
                let limit = u64::try_from(super::QUEUE_LIMIT.as_millis()).unwrap_or(u64::MAX);
                deadline_ms.min(now_ms().saturating_add(limit))
            }
            // Control messages have no queue budget.
            WorkerCommand::Status | WorkerCommand::Stop | WorkerCommand::Warm => now_ms(),
        };
        Self {
            request,
            stream,
            ticket,
            dispatch_deadline_ms,
        }
    }

    pub(super) fn still_waiting(&mut self, now: u64) -> bool {
        !peer_closed(&self.stream)
            && !refuse_expired_at(&mut self.stream, self.dispatch_deadline_ms, now)
    }

    pub(super) fn dispatch(self) -> RunningConnection {
        RunningConnection {
            request: self.request,
            stream: self.stream,
            inflight: self.ticket.begin(),
            dispatch_deadline_ms: self.dispatch_deadline_ms,
        }
    }
}

/// How long a worker that lost an executor thread keeps reporting why.
const REPLACE_PROCESS_DELAY: Duration = Duration::from_secs(30);

impl scheduler::RootIdent for QueuedConnection {
    fn root_id(&self) -> &str {
        match &self.request.command {
            WorkerCommand::Embed { root_id, .. } => root_id,
            WorkerCommand::Rerank { root_id, .. } => root_id,
            WorkerCommand::Status | WorkerCommand::Stop | WorkerCommand::Warm => "",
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
    wake: WorkerWake,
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
    /// When the executor thread was found gone; it never comes back in this process.
    executor_lost: Option<Instant>,
    executor_send: SyncSender<ExecutorCommand>,
    executor_receive: Receiver<ExecutorEvent>,
    rerank_lane: RerankLane,
    lifecycle: WorkerLifecycle,
}

pub(super) struct RunningConnection {
    pub(super) request: protocol::WorkerRequest,
    pub(super) stream: UnixStream,
    pub(super) inflight: admission::InflightTicket,
    dispatch_deadline_ms: u64,
}

impl RunningConnection {
    /// The executor owns the query now. A caller that left the queue no longer
    /// needs inference. Background batches use a single terminal reply.
    pub(super) fn begin_execution(&mut self) -> bool {
        if matches!(
            self.request.command,
            WorkerCommand::Embed {
                class: RequestClass::Background,
                ..
            }
        ) {
            return true;
        }
        !refuse_expired(&mut self.stream, self.dispatch_deadline_ms)
            && write_reply(&mut self.stream, &WorkerReply::Executing).is_ok()
    }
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
    QueryCancelled,
    Completed(Box<CompletedEmbed>),
    Unloaded,
}

impl WorkerRuntime {
    pub(super) fn new(
        config: InferenceConfig,
        cache: PathBuf,
        handshake: Handshake,
    ) -> crate::semantic_error::Result<Self> {
        let wake = WorkerWake::open().context("open inference worker wake socket")?;
        let (executor_send, executor_commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
        let (executor_events, executor_receive) = wake.channel(EXECUTOR_CHANNEL_CAPACITY);
        thread::Builder::new()
            .name("semantic-inference".into())
            .spawn(move || inference_loop(executor_commands, &executor_events))
            .with_coded_context(|| coded!(SemanticWorker, "start semantic inference thread"))?;
        let rerank_lane = RerankLane::new(config.clone(), &wake)?;
        Ok(Self {
            wake,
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
            executor_lost: None,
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
        let (parsed_send, parsed_receive) = self.wake.channel(MAX_FRAME_READERS);
        let parsed_send = Arc::new(parsed_send);
        let frame_readers = Arc::new(CachePadded::new(AtomicUsize::new(0)));
        let dropped_frames = Arc::new(CachePadded::new(AtomicU64::new(0)));
        while self.is_running() {
            let mut did_work = false;
            self.prune_queued(now_ms());
            while let Ok((stream, request)) = parsed_receive.try_recv() {
                did_work = true;
                self.handle_request(stream, request);
            }
            match socket.accept() {
                Ok((stream, _)) => {
                    did_work = true;
                    stream.set_read_timeout(Some(FRAME_READ_TIMEOUT))?;
                    if frame_readers
                        .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                            (count < MAX_FRAME_READERS).then_some(count + 1)
                        })
                        .is_err()
                    {
                        refuse_busy(stream, "too many frame readers");
                    } else {
                        let parsed_send = Arc::clone(&parsed_send);
                        let frame_readers = Arc::clone(&frame_readers);
                        let dropped_frames = Arc::clone(&dropped_frames);
                        thread::spawn(move || {
                            let mut stream = stream;
                            let request = protocol::read_request_with_deadline(
                                &mut stream,
                                Instant::now() + FRAME_READ_DEADLINE,
                            )
                            .map_err(|error| format!("protocol: {}", format_chain(&error)));
                            if let Err(TrySendError::Full((stream, _))) =
                                parsed_send.try_send((stream, request))
                            {
                                dropped_frames.fetch_add(1, Ordering::Relaxed);
                                refuse_busy(stream, "frame queue full");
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
            if did_work {
                // A caller can disappear while its frame is being admitted.
                self.prune_queued(now_ms());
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
            if self.should_idle_exit(Instant::now()) || self.should_replace_process(Instant::now())
            {
                self.lifecycle = WorkerLifecycle::Stopping;
            }
            if !did_work && self.is_running() {
                let queued = self.scheduler.queued().chain(self.rerank_lane.queued());
                self.wake.wait(socket, queued, self.maintenance_wait())?;
            }
        }
        let _ = self.executor_send.try_send(ExecutorCommand::Shutdown);
        self.rerank_lane.shutdown();
        Ok(())
    }

    /// Model idle limits and process replacement use whole seconds. Unconfigured
    /// workers need no periodic wake at all unless they lose an executor.
    fn maintenance_wait(&self) -> Option<Duration> {
        (self.config.idle_unload().is_some()
            || self.executor_lost.is_some()
            || self.rerank_lane.executor_lost().is_some())
        .then_some(Duration::from_secs(1))
    }

    /// Both lanes share admission capacity, even while an executor is blocked.
    fn prune_queued(&mut self, now: u64) {
        self.scheduler.retain_mut(|item| {
            if item.still_waiting(now) {
                return true;
            }
            if let WorkerCommand::Embed {
                class: RequestClass::Background,
                root_id,
                ..
            } = &item.request.command
            {
                self.background_roots.remove(root_id);
            }
            false
        });
        self.rerank_lane.prune_queued(now);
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
            WorkerCommand::Warm => {
                if handshake_match {
                    self.warm(Instant::now());
                }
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
            WorkerCommand::Embed { .. } => {
                if !handshake_match {
                    refuse(
                        &mut stream,
                        "handshake_mismatch: protocol, build, config, or model changed".into(),
                    );
                    return;
                }
                self.admit_embed(stream, request);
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

    fn admit_embed(&mut self, mut stream: UnixStream, request: WorkerRequest) {
        let WorkerCommand::Embed {
            class,
            root_id,
            texts,
            deadline_ms,
        } = &request.command
        else {
            return;
        };
        if refuse_expired(&mut stream, *deadline_ms) {
            return;
        }
        if *class == RequestClass::Background && self.background_roots.contains(root_id) {
            refuse(
                &mut stream,
                "semantic_root_busy: one outstanding batch per root".into(),
            );
            return;
        }
        // A batch that cannot run must not fill the queue and hide the cause.
        let now = Instant::now();
        if !self.embed_state.is_loaded()
            && !self.load_retry.is_ready(now)
            && let Some(error) = &self.load_error
        {
            refuse(&mut stream, error.clone());
            return;
        }
        let bytes = protocol::raw_input_bytes(texts);
        let ticket = match self.admission.try_admit(texts.len(), bytes) {
            Ok(ticket) => ticket,
            Err(error) => {
                refuse(&mut stream, error.to_string());
                return;
            }
        };
        if *class == RequestClass::Query && !self.embed_state.is_loaded() {
            if self.embed_state == EmbedLaneState::Unloaded {
                self.start_loader(now);
            }
            let message = self.load_error.clone().unwrap_or_else(|| {
                if self.embed_state == EmbedLaneState::Loading {
                    coded!(SemanticLoading, "embedder is loading").to_string()
                } else {
                    coded!(SemanticBusy, "model loader queue full").to_string()
                }
            });
            refuse(&mut stream, message);
            return;
        }
        if *class == RequestClass::Background {
            self.background_roots.insert(root_id.clone());
        }
        self.scheduler
            .push(*class, QueuedConnection::new(request, stream, ticket));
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
        if refuse_expired(&mut item.stream, deadline_ms) {
            if class == RequestClass::Background {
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
        let connection = item.dispatch();
        self.embed_state = EmbedLaneState::Executing;
        match self
            .executor_send
            .try_send(ExecutorCommand::Execute(connection))
        {
            Ok(()) => {}
            Err(TrySendError::Full(ExecutorCommand::Execute(connection))) => {
                self.embed_state = EmbedLaneState::Idle;
                self.dropped_commands += 1;
                if class == RequestClass::Background {
                    self.background_roots.remove(&root_id);
                }
                refuse_busy(connection.stream, "inference executor queue full");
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

    /// Whether this process lost an executor thread long enough ago to give way to
    /// a new worker, which the next request starts. The delay keeps a crash that
    /// repeats at every start from reloading models in a loop.
    fn should_replace_process(&self, now: Instant) -> bool {
        [self.executor_lost, self.rerank_lane.executor_lost()]
            .into_iter()
            .flatten()
            .any(|lost| now.saturating_duration_since(lost) >= REPLACE_PROCESS_DELAY)
    }

    /// Starts loading a configured embedder on the executor thread so the first
    /// query need not pay for a cold start within its 500 ms deadline.
    pub(super) fn start_eager_load(&mut self, now: Instant) {
        if self.config.model_dir.is_some() && self.embed_state == EmbedLaneState::Unloaded {
            self.start_loader(now);
        }
    }

    /// Restarts the idle timers and loads what is unloaded, except a model whose
    /// last load failed: only a request that needs it retries that.
    fn warm(&mut self, now: Instant) {
        self.last_used = Some(now);
        if self.load_error.is_none() {
            self.start_eager_load(now);
        }
        self.rerank_lane.warm(now);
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
        while let Some(mut item) = self.scheduler.pop() {
            refuse(&mut item.stream, error.clone());
        }
        self.background_roots.clear();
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
                Ok(ExecutorEvent::QueryCancelled) => self.embed_state = EmbedLaneState::Idle,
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
                        | WorkerCommand::Warm
                        | WorkerCommand::Rerank { .. } => (String::new(), 0, RequestClass::Query),
                    };
                    if class == RequestClass::Background {
                        self.background_roots.remove(&root_id);
                    }
                    if !refuse_expired(&mut stream, deadline_ms) {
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
                    if self.executor_lost.is_none() {
                        self.executor_lost = Some(Instant::now());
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
            EmbedLaneState::Unloaded | EmbedLaneState::Loading if self.load_error.is_some() => {
                WorkerState::Failed
            }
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

fn inference_loop(commands: Receiver<ExecutorCommand>, events: &EventSender<ExecutorEvent>) {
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
            ExecutorCommand::Execute(mut connection) => {
                if !connection.begin_execution() {
                    let _ = events.send(ExecutorEvent::QueryCancelled);
                    continue;
                }
                let RunningConnection {
                    request,
                    stream,
                    inflight,
                    ..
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

fn refuse_busy(mut stream: UnixStream, reason: &str) {
    refuse(&mut stream, coded!(SemanticBusy, "{reason}").to_string());
}

/// A frame header and payload share one write budget. A short write must
/// leave time for a healthy reader to drain a small socket buffer.
struct ReplySocket<'a> {
    stream: &'a mut UnixStream,
    deadline: Instant,
}

impl Write for ReplySocket<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_write_timeout(Some(left))?;
        self.stream.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

pub(super) fn write_reply(
    stream: &mut UnixStream,
    reply: &WorkerReply,
) -> crate::semantic_error::Result<()> {
    let mut writer = ReplySocket {
        stream,
        deadline: Instant::now() + REPLY_LIMIT,
    };
    protocol::write_reply(&mut writer, reply)
}

/// Answers one request with an error, best effort: the peer may have left.
fn refuse(stream: &mut UnixStream, message: String) {
    let _ = write_reply(stream, &WorkerReply::Error { message });
}

pub(super) fn refuse_expired(stream: &mut UnixStream, deadline_ms: u64) -> bool {
    refuse_expired_at(stream, deadline_ms, now_ms())
}

fn refuse_expired_at(stream: &mut UnixStream, deadline_ms: u64, now: u64) -> bool {
    if now < deadline_ms {
        return false;
    }
    refuse(
        stream,
        coded!(SemanticTimeout, "worker request deadline elapsed").to_string(),
    );
    true
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests;
