//! A nonblocking accept loop assembles bounded frames before tier-specific pools run them.
//! Per-root permits limit expensive work while a maintenance thread runs beside requests.
//! Panics become failures or stop the daemon without stranding accepted sockets.
use super::DaemonSocket;
use super::reconciler::{self, Maintenance};
use crate::cli_errors::{CodedContext, ErrorCodeExt, daemon_reply_from_result, reply_timeout};
use admission_refusal::{AdmissionRefusal, RefusalCause};
use anyhow::{Context, Result};
use crossbeam_utils::CachePadded;
use ingress_frames::{
    CompleteFrame, FinishedFrame, FrameFailure, FramePoll, PendingFrame, hold_refused,
    poll_refused, wait_for_ingress,
};
use semantic_fallback::SemanticAdmissionFallback;
use std::any::Any;
use std::io::ErrorKind;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use tp_kernel::request_context::RequestContext;
use tp_runtime::daemon_transport::daemon_wire_protocol::{self, DaemonReply, DaemonRequest};
use tp_runtime::daemon_transport::spool::SpoolServer;
use tp_runtime::query_deadline::QueryDeadline;
use tp_runtime::request_pool::{PoolSize, PoolSubmitCause, PooledJob, RequestClass, RequestLane};

mod admission_refusal;
mod daemon_wake;
mod ingress_frames;
mod request_admission;
mod root_work_limits;
mod semantic_fallback;
mod spool_dispatch;

use daemon_wake::DaemonWake;
use request_admission::AdmissionDecision;
pub(super) use request_admission::RequestAdmission;
pub(super) use spool_dispatch::dispatch_spooled;

/// Longest wait of the accept loop while peers hold unfinished frames, whose
/// deadlines it enforces.
const ACCEPT_POLL: Duration = Duration::from_millis(10);
/// Longest wait without peers: a connection or a stop ends it at once.
const IDLE_ACCEPT_WAIT: Duration = Duration::from_secs(60);
/// Time a request frame may take to arrive, and a reply to drain.
const FRAME_TIMEOUT: Duration = Duration::from_secs(5);
/// Leaves bounded headroom for a timeout failure after work has expired.
const EXPIRED_REPLY_GRACE: Duration = Duration::from_millis(250);
const ACCEPTS_PER_TURN: usize = 16;
/// How long a stopping server waits for a reconcile in progress before returning.
const MAINTENANCE_STOP_WAIT: Duration = Duration::from_secs(1);
/// Longest normal drain before shutdown drops the listener and its lock.
pub(super) const LISTENER_DRAIN_WAIT: Duration =
    FRAME_TIMEOUT.saturating_add(MAINTENANCE_STOP_WAIT);
/// How long a stopping server lets accepted requests finish; their clients wait
/// no longer than this for a forwarded reply anyway.
const STOP_DRAIN: Duration = tp_runtime::daemon_transport::PROXY_REPLY_WAIT;
/// One accepted request; `deadline` starts when the connection is accepted.
pub struct AcceptedRequest {
    pub context: RequestContext,
    pub args: Vec<String>,
    pub deadline: QueryDeadline,
}

/// Daemon behavior shared by request workers and the maintenance thread.
pub trait DaemonHandler: Send + Sync + 'static {
    fn request(&self, request: AcceptedRequest) -> Result<String>;
    /// Blocking startup work after the socket binds and before the accept
    /// loop: waiting clients queue in the listen backlog while it runs, and
    /// no request races it.
    fn on_bound(&self) {}
    /// Whether `reconcile` may start now. A refusal is asked again shortly, and
    /// the maintenance thread keeps answering stops meanwhile.
    fn may_reconcile(&self) -> bool {
        true
    }
    /// Reconciles the served root; runs at startup and when changes are due.
    fn reconcile(&self) -> Result<()> {
        Ok(())
    }
    /// The maintenance thread is done, so `reconcile` will not run again. The
    /// process may still answer accepted requests for a while.
    fn maintenance_ended(&self) {}
    /// Periodic maintenance on the maintenance thread.
    fn idle(&self) {}
    /// Checked after each `idle`: an error stops the server, which drains
    /// accepted requests and then returns that error.
    fn requested_exit(&self) -> Option<anyhow::Error> {
        None
    }
    /// Whether the daemon may exit once its configured idle timeout elapses.
    fn can_idle_exit(&self) -> bool {
        true
    }
}

/// Stop flag, idle-activity tracking, and the first fatal maintenance error.
pub(super) struct ServerState {
    stopping: CachePadded<AtomicBool>,
    started_at: Instant,
    last_activity_ms: CachePadded<AtomicU64>,
    pending_frames: CachePadded<AtomicUsize>,
    failure: Mutex<Option<anyhow::Error>>,
    pub(in crate::daemon) wake: DaemonWake,
}

impl Default for ServerState {
    fn default() -> Self {
        Self {
            stopping: CachePadded::new(AtomicBool::new(false)),
            started_at: Instant::now(),
            last_activity_ms: CachePadded::new(AtomicU64::new(0)),
            pending_frames: CachePadded::new(AtomicUsize::new(0)),
            failure: Mutex::new(None),
            wake: DaemonWake::open(),
        }
    }
}

impl ServerState {
    pub(super) fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }
    pub(super) fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        self.wake.wake_maintenance();
        self.wake.wake_ingress();
    }
    /// Pauses maintenance for `limit`, ending early only for a stop.
    pub(super) fn wait_unless_stopped(&self, limit: Duration) {
        self.wake.wait_until_stopped(limit, || self.stopping());
    }
    pub(super) fn touch(&self) {
        let elapsed = self
            .started_at
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        self.last_activity_ms.fetch_max(elapsed, Ordering::AcqRel);
    }
    pub(super) fn idle_elapsed(&self) -> Duration {
        let now = self
            .started_at
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        let last = self.last_activity_ms.load(Ordering::Acquire);
        Duration::from_millis(now.saturating_sub(last))
    }
    pub(super) fn set_pending_frames(&self, count: usize) {
        self.pending_frames.store(count, Ordering::Release);
    }
    pub(super) fn pending_frames(&self) -> usize {
        self.pending_frames.load(Ordering::Acquire)
    }
    pub(super) fn fail(&self, error: anyhow::Error) {
        if let Ok(mut failure) = self.failure.lock() {
            failure.get_or_insert(error);
        }
        self.stop();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AdmissionTier {
    Router,
    Coordinator,
    Root,
}

impl AdmissionTier {
    pub(super) const fn accepted_budget(self) -> Duration {
        match self {
            Self::Router => Duration::from_secs(28),
            Self::Coordinator => Duration::from_secs(24),
            Self::Root => tp_runtime::query_deadline::QUERY_DEADLINE,
        }
    }

    const fn pending_frame_capacity(self) -> usize {
        match self {
            Self::Root | Self::Coordinator => 64,
            Self::Router => 128,
        }
    }
}

/// How one daemon tier serves.
pub(super) struct ServeProfile<'a> {
    pub name: &'a str,
    pub watching: bool,
    pub pool: PoolSize,
    pub tier: AdmissionTier,
    pub spool: Option<&'a Path>,
    pub idle_timeout: Option<Duration>,
}

/// Serves `cache`'s socket until a `stop` request, a vanished watched root, or a
/// failed initial reconcile (returned as the error).
#[expect(
    clippy::print_stderr,
    reason = "daemon shutdown drain diagnostic on stderr"
)]
pub(super) fn serve<H: DaemonHandler>(
    root: &Path,
    cache: &Path,
    profile: &ServeProfile<'_>,
    handler: H,
) -> Result<()> {
    let root = root.canonicalize().context("resolve watched repository")?;
    std::fs::create_dir_all(cache)?;
    let cache = cache.canonicalize()?;
    let socket = DaemonSocket::bind(&cache, profile.tier)?;
    // Opened after the startup lock so a losing racer never discards live requests.
    let spool = profile.spool.map(SpoolServer::open).transpose()?;
    let handler = Arc::new(handler);
    // Blocking startup work (router migration) runs after the bind, before the
    // accept loop, so waiting clients queue instead of spawning a second daemon.
    handler.on_bound();
    let admission = Arc::new(RequestAdmission::new(
        profile.name,
        profile.tier,
        profile.pool,
    )?);
    let state = Arc::new(ServerState::default());
    let (finished, maintenance_done) = mpsc::sync_channel(1);
    {
        let (handler, admission, state) = (
            Arc::clone(&handler),
            Arc::clone(&admission),
            Arc::clone(&state),
        );
        let mut maintenance = Maintenance {
            root,
            cache: cache.clone(),
            watching: profile.watching,
            spool,
            spool_dir: profile.spool.map(Path::to_owned),
            idle_timeout: profile.idle_timeout,
        };
        std::thread::Builder::new()
            .name(format!("{}-reconciler", profile.name))
            .spawn(move || {
                reconciler::run(&mut maintenance, &handler, &admission, &state);
                handler.maintenance_ended();
                let _ = finished.send(maintenance.spool);
            })?;
    }
    let accepted = accept_until_stopped(
        &socket,
        &handler,
        &admission,
        &state,
        admission.accepted_budget(),
    );
    // A reconcile may outlive the server; its writer lease keeps the index coherent.
    // The spool keeps its heartbeat until the drain has answered its last claims.
    let _spool = maintenance_done.recv_timeout(MAINTENANCE_STOP_WAIT);
    // A successor may bind now; requests already accepted still get replies.
    drop(socket);
    let drained = admission.drain(STOP_DRAIN);
    admission.shutdown();
    if !drained {
        eprintln!(
            "trufflepig: daemon request drain exceeded {STOP_DRAIN:?}; stopping with unfinished requests"
        );
    }
    accepted?;
    match state
        .failure
        .lock()
        .ok()
        .and_then(|mut failure| failure.take())
    {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[expect(
    clippy::print_stderr,
    reason = "daemon pending-frame configuration diagnostic on stderr"
)]
fn accept_until_stopped<H: DaemonHandler>(
    socket: &DaemonSocket,
    handler: &Arc<H>,
    admission: &Arc<RequestAdmission>,
    state: &Arc<ServerState>,
    accepted_budget: Duration,
) -> Result<()> {
    let capacity = admission.pending_frame_capacity();
    let mut pending: Vec<PendingFrame> = Vec::with_capacity(capacity);
    let mut refused: Vec<PendingFrame> = Vec::with_capacity(capacity);
    while !state.stopping() {
        let mut made_progress = poll_pending(&mut pending, handler, admission, state);
        made_progress |= poll_refused(&mut refused);

        for _ in 0..ACCEPTS_PER_TURN {
            match socket.listener.accept() {
                Ok((stream, _)) => {
                    made_progress = true;
                    state.touch();
                    if pending.len() == capacity {
                        let snapshot = admission.ingress().snapshot();
                        let refusal = AdmissionRefusal::new(
                            admission.ingress().name(),
                            snapshot.queue_depth,
                            snapshot.queue_capacity,
                            RefusalCause::QueueFull,
                        )
                        .with_active_verb(snapshot.active_verb);
                        refuse_busy_nonblocking(&stream, &refusal);
                        hold_refused(&mut refused, stream, capacity);
                        continue;
                    }
                    let deadline = QueryDeadline::after(accepted_budget);
                    match PendingFrame::new(stream, deadline, FRAME_TIMEOUT) {
                        Ok(frame) => pending.push(frame),
                        Err(error) => eprintln!(
                            "trufflepig: could not configure pending daemon frame: {error}"
                        ),
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error).context("accept daemon request"),
            }
        }
        state.set_pending_frames(pending.len() + refused.len());
        if !made_progress {
            let wake = state.wake.ingress_fd();
            let idle = pending.is_empty() && refused.is_empty() && wake.is_some();
            let limit = if idle { IDLE_ACCEPT_WAIT } else { ACCEPT_POLL };
            wait_for_ingress(&socket.listener, wake, &pending, &refused, limit);
            state.wake.drain_ingress();
        }
    }
    // Frames accepted before the stop still get their answers. The listener takes
    // no new connections here, and each frame ends within its own budget.
    while !pending.is_empty() || !refused.is_empty() {
        let progressed =
            poll_pending(&mut pending, handler, admission, state) | poll_refused(&mut refused);
        if !progressed {
            std::thread::sleep(ACCEPT_POLL);
        }
    }
    Ok(())
}

/// Polls each pending frame once, dispatching those that finish. Reports whether
/// any peer made progress, so an idle turn is the only turn that waits.
fn poll_pending<H: DaemonHandler>(
    pending: &mut Vec<PendingFrame>,
    handler: &Arc<H>,
    admission: &Arc<RequestAdmission>,
    state: &Arc<ServerState>,
) -> bool {
    let mut progressed = false;
    let mut index = 0;
    while index < pending.len() {
        match pending[index].poll() {
            FramePoll::Idle => index += 1,
            FramePoll::Progressed => {
                progressed = true;
                index += 1;
            }
            FramePoll::Finished => {
                progressed = true;
                let finished = pending.swap_remove(index).finish();
                dispatch_finished_frame(finished, handler, admission, state);
            }
        }
    }
    progressed
}

fn dispatch_finished_frame<H: DaemonHandler>(
    finished: FinishedFrame,
    handler: &Arc<H>,
    admission: &Arc<RequestAdmission>,
    state: &Arc<ServerState>,
) {
    let (stream, label, job): (UnixStream, &'static str, PooledJob) = match finished {
        FinishedFrame::Complete(CompleteFrame {
            stream,
            bytes,
            deadline,
        }) => {
            let (handler, admission, state) = (
                Arc::clone(handler),
                Arc::clone(admission),
                Arc::clone(state),
            );
            let response_stream = match stream.try_clone() {
                Ok(stream) => stream,
                Err(error) => {
                    let snapshot = admission.ingress().snapshot();
                    let refusal = AdmissionRefusal::clone_failed(
                        admission.ingress().name(),
                        snapshot.queue_depth,
                        snapshot.queue_capacity,
                        &error,
                    )
                    .with_active_verb(snapshot.active_verb);
                    refuse_busy_nonblocking(&stream, &refusal);
                    return;
                }
            };
            let job: PooledJob = Box::new(move || {
                intake_frame(
                    &Arc::new(response_stream),
                    bytes,
                    deadline,
                    &handler,
                    &admission,
                    &state,
                )
            });
            (stream, "frame", job)
        }
        FinishedFrame::Failed(stream, failure) => {
            let response_stream = match stream.try_clone() {
                Ok(stream) => stream,
                Err(_) => return,
            };
            let job: PooledJob = Box::new(move || handle_frame_failure(&response_stream, failure));
            (stream, "frame-error", job)
        }
    };
    if let Err((cause, _job)) = admission.ingress().submit_labeled(label, job) {
        let snapshot = admission.ingress().snapshot();
        refuse_busy_nonblocking(
            &stream,
            &refusal_for_snapshot(admission.ingress().name(), snapshot, cause),
        );
    }
}

fn configure(stream: &UnixStream) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(FRAME_TIMEOUT))
}

struct BoundedFrameWriter<'a> {
    stream: &'a UnixStream,
    ends: Instant,
    request_deadline: Option<&'a QueryDeadline>,
}

impl std::io::Write for BoundedFrameWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let remaining = self.ends.saturating_duration_since(Instant::now());
        let remaining = self
            .request_deadline
            .map_or(remaining, |deadline| remaining.min(deadline.remaining()));
        if remaining.is_zero() {
            return Err(std::io::Error::from(ErrorKind::TimedOut));
        }
        self.stream.set_write_timeout(Some(remaining))?;
        let mut writer = self.stream;
        let result = std::io::Write::write(&mut writer, bytes);
        if Instant::now() >= self.ends || self.request_deadline.is_some_and(QueryDeadline::expired)
        {
            return Err(std::io::Error::from(ErrorKind::TimedOut));
        }
        result
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if Instant::now() >= self.ends || self.request_deadline.is_some_and(QueryDeadline::expired)
        {
            return Err(std::io::Error::from(ErrorKind::TimedOut));
        }
        let mut writer = self.stream;
        std::io::Write::flush(&mut writer)
    }
}

fn write_bounded_reply(
    stream: &UnixStream,
    reply: &DaemonReply,
    budget: Duration,
    request_deadline: Option<&QueryDeadline>,
) -> Result<()> {
    let mut writer = BoundedFrameWriter {
        stream,
        ends: Instant::now() + budget,
        request_deadline,
    };
    Ok(daemon_wire_protocol::write_reply(&mut writer, reply)?)
}

/// Writes one small overload reply without holding the accept loop on a peer.
/// The write side then closes, so the peer reads a complete reply.
fn refuse_busy_nonblocking(stream: &UnixStream, refusal: &AdmissionRefusal<'_>) {
    refusal.log();
    let reply = DaemonReply::Failure {
        message: refusal.message(),
    };
    let mut encoded = Vec::with_capacity(256);
    if daemon_wire_protocol::write_reply(&mut encoded, &reply).is_err()
        || stream.set_nonblocking(true).is_err()
    {
        return;
    }
    let mut writer = stream;
    let _ = std::io::Write::write(&mut writer, &encoded);
    let _ = stream.shutdown(Shutdown::Write);
}

fn write_refusal(stream: &UnixStream, refusal: &AdmissionRefusal<'_>) {
    refusal.log();
    let reply = DaemonReply::Failure {
        message: refusal.message(),
    };
    log_reply_failure(
        "daemon refusal response failed",
        write_bounded_reply(stream, &reply, FRAME_TIMEOUT, None),
    );
}

fn write_refusal_shared(stream: &UnixStream, refusal: &AdmissionRefusal<'_>) {
    write_refusal(stream, refusal);
}

fn write_result(stream: &UnixStream, result: Result<String>) {
    let budget = result
        .as_ref()
        .err()
        .filter(|error| tp_kernel::coded_error::ErrorCode::TimedOut.is_code_of(error))
        .map_or(FRAME_TIMEOUT, |_| EXPIRED_REPLY_GRACE);
    let reply = daemon_reply_from_result(result);
    log_reply_failure(
        "daemon response failed",
        write_bounded_reply(stream, &reply, budget, None),
    );
}

/// Preserves a downstream reply timeout while making this expired bounded
/// request's own deadline the leading terminal failure.
fn normalize_owned_query_timeout(
    class: RequestClass,
    result: Result<String>,
    deadline: &QueryDeadline,
) -> Result<String> {
    let expired_own_budget = bounded_query_class(class)
        && deadline.time_expired()
        && result
            .as_ref()
            .err()
            .is_some_and(|error| reply_timeout(error).is_some());
    if expired_own_budget {
        result.map_err(|error| {
            error.with_coded_context(|| coded!(TimedOut, "query deadline expired"))
        })
    } else {
        result
    }
}

#[expect(
    clippy::print_stderr,
    reason = "daemon reply write failure diagnostic on stderr"
)]
fn log_reply_failure(prefix: &str, result: Result<()>) {
    if let Err(error) = result
        && !peer_disconnected(&error)
    {
        eprintln!("trufflepig: {prefix}: {error:#}");
    }
}

fn peer_disconnected(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                ErrorKind::BrokenPipe
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::NotConnected
                    | ErrorKind::UnexpectedEof
            )
        })
    })
}

fn refusal_for_snapshot<'a>(
    pool: &'a str,
    snapshot: tp_runtime::request_pool::PoolSnapshot,
    cause: PoolSubmitCause,
) -> AdmissionRefusal<'a> {
    let cause = match cause {
        PoolSubmitCause::Full => RefusalCause::QueueFull,
        PoolSubmitCause::Closed => RefusalCause::PoolClosed,
    };
    AdmissionRefusal::new(pool, snapshot.queue_depth, snapshot.queue_capacity, cause)
        .with_active_verb(snapshot.active_verb)
}

/// Runs one request, turning a panic into an `internal_error` reply.
fn guarded_request(handler: &impl DaemonHandler, request: AcceptedRequest) -> Result<String> {
    catch_unwind(AssertUnwindSafe(|| handler.request(request))).unwrap_or_else(|panic| {
        anyhow::bail!(coded!(InternalError, "{}", panic_message(panic.as_ref())))
    })
}

/// The text a panic was raised with.
pub(super) fn panic_message(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic without a message".to_owned())
}

/// A peer that closed before sending a request (a liveness probe) gets no reply.
fn closed_before_request(error: &anyhow::Error) -> bool {
    crate::cli_errors::has_io_error_kind(error, |kind| kind == ErrorKind::UnexpectedEof)
}

fn handle_frame_failure(stream: &UnixStream, failure: FrameFailure) {
    match failure {
        FrameFailure::TimedOut(_error) => {
            if configure(stream).is_err() {
                return;
            }
            let reply = DaemonReply::Failure {
                message: coded!(TimedOut, "phase=reading_frame").to_string(),
            };
            log_reply_failure(
                "daemon response failed",
                write_bounded_reply(stream, &reply, EXPIRED_REPLY_GRACE, None),
            );
        }
        FrameFailure::InvalidLength(length) => {
            if configure(stream).is_err() {
                return;
            }
            write_result(
                stream,
                Err(anyhow::anyhow!(
                    "daemon frame exceeds {} bytes",
                    daemon_wire_protocol::REQUEST_LIMIT
                )
                .context(format!("invalid frame length {length}"))),
            );
        }
        FrameFailure::Io(error) => {
            let error = anyhow::Error::new(error).context("read daemon frame");
            if !closed_before_request(&error) {
                if configure(stream).is_err() {
                    return;
                }
                write_result(stream, Err(error));
            }
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "single socket-frame decode, classify, admit, and lane-submit pipeline"
)]
fn intake_frame<H: DaemonHandler>(
    stream: &Arc<UnixStream>,
    bytes: Vec<u8>,
    deadline: QueryDeadline,
    handler: &Arc<H>,
    admission: &RequestAdmission,
    state: &Arc<ServerState>,
) {
    if let Err(error) = configure(stream) {
        write_result(stream, Err(error.into()));
        return;
    }
    let deadline = deadline.with_peer(Arc::clone(stream));
    if deadline.expired() {
        write_result(
            stream,
            Err(anyhow::anyhow!(coded!(
                TimedOut,
                "query deadline expired before decode"
            ))),
        );
        return;
    }
    let request = daemon_wire_protocol::read_request(&mut std::io::Cursor::new(bytes));
    match request {
        Ok(DaemonRequest::Arguments { context, args }) => {
            let context = *context;
            if deadline.expired() {
                write_result(
                    stream,
                    Err(anyhow::anyhow!(coded!(
                        TimedOut,
                        "query deadline expired before classification"
                    ))),
                );
                return;
            }
            let classified = match crate::cli::classify_daemon_request(&args) {
                Ok(classified) => classified,
                Err(error) => {
                    write_result(stream, Err(error));
                    return;
                }
            };
            if deadline.expired() {
                write_result(
                    stream,
                    Err(anyhow::anyhow!(coded!(
                        TimedOut,
                        "query deadline expired during classification"
                    ))),
                );
                return;
            }
            let original_class = classified.class;
            let (_, original_pool) = admission.execution(original_class);
            let admitted = match admission.admit(&classified, args) {
                Ok(AdmissionDecision::Admitted(admitted)) => *admitted,
                Ok(AdmissionDecision::RootLimit(limit)) => {
                    let snapshot = original_pool.snapshot();
                    let refusal = AdmissionRefusal::new(
                        original_pool.name(),
                        snapshot.queue_depth,
                        snapshot.queue_capacity,
                        RefusalCause::RootLimit,
                    )
                    .with_active_verb(snapshot.active_verb)
                    .with_root_limit(limit.outstanding, limit.limit);
                    write_refusal_shared(stream, &refusal);
                    return;
                }
                Err(error) => {
                    write_result(stream, Err(error));
                    return;
                }
            };
            if deadline.expired() {
                write_result(
                    stream,
                    Err(anyhow::anyhow!(coded!(
                        TimedOut,
                        "query deadline expired during admission"
                    ))),
                );
                return;
            }
            let class = admitted.class;
            let args = admitted.args;
            let permit = admitted.permit;
            let fallback = admitted.fallback;
            let (_, pool) = admission.execution(class);
            let job: PooledJob = {
                let (handler, stream, state) =
                    (Arc::clone(handler), Arc::clone(stream), Arc::clone(state));
                Box::new(move || {
                    let _permit = permit;
                    run_connection_request(
                        &stream, &deadline, class, context, args, &handler, fallback,
                    );
                    state.touch();
                })
            };
            if let Err((cause, job)) = pool.submit_labeled(class.verb, job) {
                drop(job);
                let snapshot = pool.snapshot();
                write_refusal_shared(stream, &refusal_for_snapshot(pool.name(), snapshot, cause));
            }
        }
        Ok(DaemonRequest::Stop) => {
            state.stop();
            let reply = DaemonReply::Success {
                output: "{\"status\":\"stopped\"}".to_owned(),
            };
            log_reply_failure(
                "daemon response failed",
                write_bounded_reply(stream, &reply, FRAME_TIMEOUT, None),
            );
        }
        Err(error) => {
            let error: anyhow::Error = error.into();
            if !closed_before_request(&error) {
                write_result(stream, Err(error));
            }
        }
    }
}

fn run_connection_request<H: DaemonHandler>(
    stream: &Arc<UnixStream>,
    deadline: &QueryDeadline,
    class: RequestClass,
    context: RequestContext,
    args: Vec<String>,
    handler: &Arc<H>,
    fallback: Option<SemanticAdmissionFallback>,
) {
    let result = if deadline.expired() {
        Err(anyhow::anyhow!(coded!(
            TimedOut,
            "query deadline expired or peer closed"
        )))
    } else {
        guarded_request(
            &**handler,
            AcceptedRequest {
                context,
                args,
                deadline: deadline.clone(),
            },
        )
    };
    let result = apply_semantic_fallback(result, fallback);
    let result = if result.is_ok() && discards_late_result(class, deadline) {
        Err(anyhow::anyhow!(coded!(
            TimedOut,
            "query deadline expired or peer closed"
        )))
    } else {
        result
    };
    let result = normalize_owned_query_timeout(class, result, deadline);
    write_result(stream, result);
}

fn apply_semantic_fallback(
    result: Result<String>,
    fallback: Option<SemanticAdmissionFallback>,
) -> Result<String> {
    match (fallback, result) {
        (Some(fallback), Ok(output)) => fallback.annotate(&output),
        (_, result) => result,
    }
}

fn bounded_query_class(class: RequestClass) -> bool {
    class.lane == RequestLane::Regex
        || class.lane == RequestLane::Semantic
        || (class.lane == RequestLane::Query
            && matches!(
                class.verb,
                "search"
                    | "show"
                    | "more"
                    | "ctx"
                    | "refs"
                    | "map"
                    | "status"
                    | "doctor"
                    | "hist"
                    | "since"
                    | "diff"
                    | "blame"
                    | "hist-status"
                    | "session"
                    | "audit"
                    | "semantic"
            ))
}

/// Whether a successful result that finished after its deadline becomes `timed_out`.
/// Only handlers that observe the deadline while working discard late results; the
/// others finish regardless, and their results still fit the router and client budgets.
/// A withdrawn request (peer or spool claim gone) never gets its late result.
fn discards_late_result(class: RequestClass, deadline: &QueryDeadline) -> bool {
    bounded_query_class(class)
        && deadline.expired()
        && (deadline_observing_class(class) || deadline.cancelled())
}

/// Bounded classes whose handlers take the query deadline cooperatively
/// (`docs/runtime-contract.md`). History, doctor, session, audit, and
/// `semantic status` run without it.
fn deadline_observing_class(class: RequestClass) -> bool {
    class.lane == RequestLane::Regex
        || class.lane == RequestLane::Semantic
        || (class.lane == RequestLane::Query
            && matches!(
                class.verb,
                "search" | "show" | "more" | "ctx" | "refs" | "map" | "status"
            ))
}

#[cfg(test)]
mod tests;
