//! Shared per-user inference worker and foreground client.

mod admission;
mod client;
mod engine;
mod lease;
mod load_retry;
mod protocol;
#[cfg(feature = "semantic")]
pub(crate) mod query_exchange;
mod request_clock;
mod rerank_executor;
mod scheduler;
mod status;
mod worker_runtime;

pub use admission::{AdmissionController, AdmissionTicket};
pub use protocol::Handshake;
pub use scheduler::{FairScheduler, RequestClass};
pub use status::{WorkerState, WorkerStatus};
use tp_kernel::coded_error::CodedContext;

use super::Embedding;
use crate::{
    VerifiedAssetDigests,
    runtime_config::InferenceConfig,
    semantic_error::{Result, SemanticError},
};
use client::{configure_io, connect};
use engine::{Engine, open_engine};
use lease::{WorkerLease, WorkerSocket, worker_cache_dir};
use protocol::{WorkerCommand, WorkerReply};
use request_clock::RequestClock;
use std::{
    env,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::{Duration, Instant},
};
use tp_runtime::background_process::{
    BackgroundOwner, current_background_executable, spawn_background_for,
};
use worker_runtime::WorkerRuntime;

pub const QUERY_DEADLINE: Duration = Duration::from_millis(500);
pub const RERANK_DEADLINE: Duration = Duration::from_millis(1500);
/// Four socket polling intervals bound the wait for interactive dispatch.
const QUEUE_LIMIT: Duration = Duration::from_millis(100);
const BACKGROUND_DEADLINE: Duration = Duration::from_secs(60);
const CONTROL_DEADLINE: Duration = Duration::from_millis(500);
const WORKER_COMMAND: &str = "semantic-worker-serve";

/// Owns one foreground model and the same device/model lease as the worker.
/// Keep this value alive while a no-daemon indexing sweep submits batches.
pub struct ForegroundSession {
    engine: Box<dyn Engine>,
    _lease: WorkerLease,
}

impl ForegroundSession {
    pub fn open(root_id: &Path) -> Result<Self> {
        if !cfg!(feature = "semantic") {
            let _ = root_id;
            return Err(crate::unavailable());
        }
        let config = InferenceConfig::load()?;
        require_foreground_cuda_mask(&config)?;
        let cache = worker_cache_dir()?;
        let lease = WorkerLease::acquire(&cache)?;
        let engine = open_engine(&config, &cache, &mut VerifiedAssetDigests::default())?;
        let _ = root_id;
        Ok(Self {
            _lease: lease,
            engine,
        })
    }

    pub fn embed_batch(&mut self, texts: &[String]) -> Result<Vec<Embedding>> {
        protocol::validate_inputs(texts)?;
        self.engine.embed_batch(texts)
    }
}

/// Start the worker without waiting for model initialization.
pub fn ensure_started(cache_identity: &Path) -> Result<WorkerStatus> {
    if !cfg!(feature = "semantic") {
        let _ = cache_identity;
        return Err(crate::unavailable());
    }
    let config = InferenceConfig::load()?;
    let cache = worker_cache_dir()?;
    if let Ok(status) = request_status(&cache, &config) {
        return Ok(status);
    }
    start_worker(cache_identity, &config, &cache)?;
    Ok(WorkerStatus::loading(&config))
}

fn start_worker(cache_identity: &Path, config: &InferenceConfig, cache: &Path) -> Result<()> {
    let executable = match env::var_os("TRUFFLEPIG_WORKER_BINARY") {
        Some(executable) => PathBuf::from(executable),
        None => current_background_executable(cache, BackgroundOwner::InferenceClient)?,
    };
    let mut command = Command::new(&executable);
    command.arg(WORKER_COMMAND);
    command.env("TRUFFLEPIG_WORKER_CACHE", cache);
    command.env("TRUFFLEPIG_WORKER_ROOT", cache_identity);
    if let Some(visible) = config.cuda_visible_devices() {
        // A UUID visibility mask makes CUDA ordinals refer to the configured
        // physical devices regardless of host enumeration order; it covers
        // both the embedding and (when distinct) the reranking device.
        command.env("CUDA_VISIBLE_DEVICES", visible);
    }
    if let Some(runtime) = config.runtime_library.as_deref() {
        command.env("ORT_DYLIB_PATH", runtime);
    }
    spawn_background_for(
        &mut command,
        &executable,
        "semantic inference worker",
        cache,
    )?;
    Ok(())
}

/// Shortest time between two workers that [`warm`] starts in one process. A
/// worker that cannot stay up must not be started again on every call.
const WARM_START_INTERVAL: Duration = Duration::from_secs(600);

/// A missing socket can mean a worker has just started. Never wait behind or
/// duplicate a concurrent launch from another query or warmup in this process.
fn request_start(
    root: &Path,
    config: &InferenceConfig,
    cache: &Path,
    interval: Duration,
) -> Result<()> {
    static LAST_START: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last_start = match LAST_START.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
        Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
    };
    if last_start.is_none_or(|started| started.elapsed() >= interval) {
        *last_start = Some(Instant::now());
        start_worker(root, config, cache)?;
    }
    Ok(())
}

/// Tells the shared worker that an agent is at work, starting one if none runs.
/// It does not wait for the models or for a reply.
pub fn warm(cache_identity: &Path) -> Result<()> {
    if !cfg!(feature = "semantic") {
        let _ = cache_identity;
        return Err(crate::unavailable());
    }
    let config = InferenceConfig::load()?;
    if config.model_dir.is_none() && !config.rerank_enabled() {
        return Ok(());
    }
    let cache = worker_cache_dir()?;
    let clock = RequestClock::start(&config, CONTROL_DEADLINE);
    let (request, deadline) = (clock.request(WorkerCommand::Warm), clock.deadline);
    let mut stream = match connect(&cache, deadline) {
        Ok(stream) => stream,
        Err(error)
            if error.kind() == ErrorKind::NotFound
                || error.kind() == ErrorKind::ConnectionRefused =>
        {
            return request_start(cache_identity, &config, &cache, WARM_START_INTERVAL);
        }
        Err(error) => return Err(error.into()),
    };
    configure_io(&stream, deadline)?;
    protocol::write_request_with_deadline(&mut stream, &request, deadline)
}

/// Return worker state without opening its model.
pub fn status(_: &Path) -> Result<WorkerStatus> {
    if !cfg!(feature = "semantic") {
        return Err(crate::unavailable());
    }
    let config = InferenceConfig::load()?;
    let cache = worker_cache_dir()?;
    match request_status(&cache, &config) {
        Ok(status) => Ok(status),
        Err(error) if is_not_running(&error) => Ok(WorkerStatus::not_running(&config)),
        Err(error) => Err(error),
    }
}

/// Ask the worker to exit. This operation never initializes inference.
pub fn stop(_: &Path) -> Result<WorkerStatus> {
    if !cfg!(feature = "semantic") {
        return Err(crate::unavailable());
    }
    let config = InferenceConfig::load()?;
    let cache = worker_cache_dir()?;
    let clock = RequestClock::start(&config, CONTROL_DEADLINE);
    let (request, deadline) = (clock.request(WorkerCommand::Stop), clock.deadline);
    let stream = match connect(&cache, deadline) {
        Ok(stream) => stream,
        Err(error)
            if error.kind() == ErrorKind::NotFound
                || error.kind() == ErrorKind::ConnectionRefused =>
        {
            return Ok(WorkerStatus::not_running(&config));
        }
        Err(error) => return Err(error.into()),
    };
    let mut stream = stream;
    configure_io(&stream, deadline)?;
    protocol::write_request_with_deadline(&mut stream, &request, deadline)?;
    match protocol::read_reply_with_deadline(&mut stream, deadline)? {
        WorkerReply::Status(status) => Ok(*status),
        WorkerReply::Error { message } => Err(coded!(SemanticWorker, "{message}").into()),
        WorkerReply::Executing | WorkerReply::Embeddings { .. } | WorkerReply::Scores { .. } => {
            Err(coded!(SemanticWorker, "invalid stop response").into())
        }
    }
}

/// Submit a bounded background batch to the shared worker.
pub fn embed_background(root_id: &Path, texts: &[String]) -> Result<Vec<Embedding>> {
    if !cfg!(feature = "semantic") {
        return Err(crate::unavailable());
    }
    protocol::validate_inputs(texts)?;
    let config = InferenceConfig::load()?;
    let cache = worker_cache_dir()?;
    let clock = RequestClock::start(&config, BACKGROUND_DEADLINE);
    let deadline_instant = clock.deadline;
    let request = clock.request(WorkerCommand::Embed {
        class: RequestClass::Background,
        root_id: root_id.to_string_lossy().into_owned(),
        texts: texts.to_vec(),
        deadline_ms: clock.unix_deadline_ms()?,
    });
    let mut stream = match connect(&cache, deadline_instant) {
        Ok(stream) => stream,
        Err(error)
            if error.kind() == ErrorKind::NotFound
                || error.kind() == ErrorKind::ConnectionRefused =>
        {
            let _ = ensure_started_until(root_id, deadline_instant)?;
            return Err(coded!(SemanticLoading, "inference worker is starting").into());
        }
        Err(error) => return Err(error.into()),
    };
    configure_io(&stream, deadline_instant)?;
    protocol::write_request_with_deadline(&mut stream, &request, deadline_instant)?;
    match protocol::read_reply_with_deadline(&mut stream, deadline_instant)? {
        WorkerReply::Embeddings { values } => values
            .into_iter()
            .map(|values| Embedding::from_values(&values))
            .collect(),
        WorkerReply::Error { message } => Err(background_failure(message)),
        WorkerReply::Executing | WorkerReply::Status(_) | WorkerReply::Scores { .. } => {
            Err(coded!(SemanticWorker, "invalid embedding response").into())
        }
    }
}

/// Keep admission failures typed so preparation can distinguish overload from
/// an invalid batch. Other engine failures keep their worker classification.
fn background_failure(message: String) -> SemanticError {
    use tp_kernel::coded_error::{CodedFailure, ErrorCode, relayed_error};

    let failure = relayed_error(message);
    match failure.error_code() {
        Some(ErrorCode::SemanticBusy | ErrorCode::SemanticAdmission) => failure.into(),
        _ => coded!(SemanticWorker, "{failure}").into(),
    }
}

/// Run the worker command in the foreground. Both configured models begin
/// loading on their executor threads at startup while the socket serves status.
pub fn serve(cache_override: Option<&Path>) -> Result<()> {
    if !cfg!(feature = "semantic") {
        let _ = cache_override;
        return Err(crate::unavailable());
    }
    let config = InferenceConfig::load()?;
    prepare_runtime(&config)?;
    let cache = match cache_override {
        Some(path) => path.to_owned(),
        None => env::var_os("TRUFFLEPIG_WORKER_CACHE")
            .map(PathBuf::from)
            .unwrap_or(worker_cache_dir()?),
    };
    let socket = WorkerSocket::bind(&cache)?;
    let handshake = Handshake::for_config(&config);
    let mut state = WorkerRuntime::new(config, cache, handshake)?;
    state.start_eager_load(Instant::now());
    state.run(&socket)?;
    drop(socket);
    exit_without_teardown()
}

/// Ends the worker once its socket and lease are released. A model thread may still
/// be loading, running or freeing its engine, and exit handlers would unload the CUDA
/// runtime under it and crash. The driver reclaims the GPU memory of a dead process.
#[expect(unsafe_code, reason = "end the process without its exit handlers")]
fn exit_without_teardown() -> ! {
    // SAFETY: `_exit` takes no pointers and never returns; the worker has no output
    // to flush and no files to finish.
    unsafe { libc::_exit(0) }
}

#[expect(
    unsafe_code,
    reason = "set ORT_DYLIB_PATH single-threaded before worker loader threads spawn"
)]
fn prepare_runtime(config: &InferenceConfig) -> Result<()> {
    if let Some(runtime) = config.runtime_library.as_deref() {
        // SAFETY: called at worker process startup before any background or
        // loader thread is spawned; ONNX Runtime reads ORT_DYLIB_PATH later.
        unsafe {
            env::set_var("ORT_DYLIB_PATH", runtime);
        }
    }
    Ok(())
}

fn require_foreground_cuda_mask(config: &InferenceConfig) -> Result<()> {
    if config.provider != crate::runtime_config::InferenceProvider::Cuda {
        return Ok(());
    }
    let expected = config
        .cuda_visible_devices()
        .with_coded_context(|| coded!(InferenceConfigInvalid, "cuda requires gpu_uuid"))?;
    let visible = env::var("CUDA_VISIBLE_DEVICES").unwrap_or_default();
    if visible != expected {
        return Err(coded!(
            SemanticCuda,
            "foreground inference requires CUDA_VISIBLE_DEVICES={expected}"
        )
        .into());
    }
    Ok(())
}

fn request_status(cache: &Path, config: &InferenceConfig) -> Result<WorkerStatus> {
    client::request_status(cache, &RequestClock::start(config, CONTROL_DEADLINE))
}

fn ensure_started_until(cache_identity: &Path, deadline: Instant) -> Result<WorkerStatus> {
    let config = InferenceConfig::load()?;
    let cache = worker_cache_dir()?;
    let left = deadline.saturating_duration_since(Instant::now());
    if let Ok(status) = client::request_status(&cache, &RequestClock::start(&config, left)) {
        return Ok(status);
    }
    if Instant::now() >= deadline {
        return Err(coded!(
            SemanticTimeout,
            "request exceeded its deadline while starting worker"
        )
        .into());
    }
    start_worker(cache_identity, &config, &cache)?;
    Ok(WorkerStatus::loading(&config))
}

fn is_not_running(error: &SemanticError) -> bool {
    error.is_io_kind(|kind| matches!(kind, ErrorKind::NotFound | ErrorKind::ConnectionRefused))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_admission_codes_survive_relay_and_engine_failures_keep_worker_context() {
        use tp_kernel::coded_error::ErrorCode;

        for (message, code) in [
            ("semantic_busy: queue full", ErrorCode::SemanticBusy),
            (
                "semantic_admission: too large",
                ErrorCode::SemanticAdmission,
            ),
            ("provider failed", ErrorCode::SemanticWorker),
        ] {
            let failure = background_failure(message.into());
            assert!(code.matches(&failure), "{failure}");
            assert!(failure.to_string().contains(message));
        }
    }

    #[test]
    fn worker_constants_preserve_query_budget() {
        assert_eq!(QUERY_DEADLINE, Duration::from_millis(500));
        assert_eq!(RERANK_DEADLINE, Duration::from_millis(1500));
    }
}
