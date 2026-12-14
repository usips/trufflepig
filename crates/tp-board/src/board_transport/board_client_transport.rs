//! One capability probe precedes board dispatch; local fallback requires the database pin.
use crate::board_grammar::BoardArguments;
use crate::board_transport_error::{BoardTransportError, Result};
use crate::{
    BoardHost,
    board_grammar::{self, BoardCommand},
};
use std::{
    error::Error as StdError,
    fmt,
    path::{Path, PathBuf},
    time::SystemTime,
};
use tp_board_domain::{
    BOARD_API, BoardRequest, BoardRequestKey,
    board_protocol::{AgentClaims, BoardOp},
};
use tp_board_store::BoardConfig;
use tp_kernel::coded_error::{CodedContext, CodedError, CodedFailure, ErrorCode};
use tp_kernel::request_context::RequestContext;
use tp_runtime::query_deadline::QueryDeadline;

mod local_access;

/// Retains the router capability only while this transport serves requests.
#[derive(Default)]
pub struct BoardClientTransport {
    probed_api: Option<u32>,
}

trait BoardGateway {
    fn request(
        &mut self,
        args: &[String],
        context: &RequestContext,
        deadline: &QueryDeadline,
    ) -> Result<Option<String>>;
    fn ensure(&mut self, deadline: &QueryDeadline);

    /// Checks whether the known router socket is denied after normal routing
    /// has already tried both the socket and sandbox spool.
    fn probe_socket(&mut self, path: &Path) -> std::io::Result<()> {
        local_access::probe_socket(path)
    }
}

/// Routes through the system router; `ensure_router` starts it when absent.
struct SystemGateway<E> {
    ensure_router: fn(&QueryDeadline) -> std::result::Result<(), E>,
}
impl<E> BoardGateway for SystemGateway<E> {
    fn request(
        &mut self,
        args: &[String],
        context: &RequestContext,
        deadline: &QueryDeadline,
    ) -> Result<Option<String>> {
        tp_runtime::daemon_transport::router_request_by(args, context, deadline.clone())
            .map_err(Into::into)
    }
    fn ensure(&mut self, deadline: &QueryDeadline) {
        let _ = (self.ensure_router)(deadline);
    }
}

struct PreparedRequest<'a> {
    forwarded: &'a [String],
    options: &'a BoardArguments,
    command: &'a BoardCommand,
    context: &'a RequestContext,
}

struct PreparedTransport<'a> {
    gateway: &'a mut dyn BoardGateway,
    load: &'a mut dyn FnMut() -> Result<BoardConfig>,
    runtime: Option<&'a Path>,
    spool: &'a Path,
    deadline: &'a QueryDeadline,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum RequestDispatch {
    Preflight,
    Dispatched,
}

enum ProbeOutcome {
    Ready,
    ShortCircuit(String),
}

impl BoardClientTransport {
    /// Sends a prepared request: `forwarded` is the router argv for `options`,
    /// and `ensure_router` starts the system router when none answers.
    pub fn run<E>(
        &mut self,
        forwarded: &[String],
        options: &BoardArguments,
        context: &RequestContext,
        ensure_router: fn(&QueryDeadline) -> std::result::Result<(), E>,
        deadline: &QueryDeadline,
    ) -> Result<String> {
        let command = board_grammar::parse(options, None)?;
        let encoded = tp_runtime::daemon_transport::request_encoded_size(forwarded, context)?;
        if encoded > tp_runtime::daemon_transport::MAX_DAEMON_REQUEST_BYTES {
            return Err(coded!(
                InvalidBody,
                "encoded board request is {encoded} bytes; maximum is {} bytes; split the plan",
                tp_runtime::daemon_transport::MAX_DAEMON_REQUEST_BYTES
            )
            .into());
        }
        let runtime = tp_runtime::runtime_paths::system_dir();
        let spool = tp_runtime::runtime_paths::spool_dir();
        let request = PreparedRequest {
            forwarded,
            options,
            command: &command,
            context,
        };
        let mut gateway = SystemGateway { ensure_router };
        let mut load = || BoardConfig::load().map_err(BoardTransportError::from);
        let mut transport = PreparedTransport {
            gateway: &mut gateway,
            load: &mut load,
            runtime: runtime.as_deref(),
            spool: &spool,
            deadline,
        };
        self.run_prepared(&request, &mut transport)
    }

    fn run_prepared(
        &mut self,
        request: &PreparedRequest<'_>,
        transport: &mut PreparedTransport<'_>,
    ) -> Result<String> {
        match self.run_prepared_inner(request, transport) {
            Err(error)
                if is_feedback_command(request.command) && is_request_deadline_expired(&error) =>
            {
                failed_request(request, transport, RequestDispatch::Preflight, error)
            }
            result => result,
        }
    }

    fn run_prepared_inner(
        &mut self,
        request: &PreparedRequest<'_>,
        transport: &mut PreparedTransport<'_>,
    ) -> Result<String> {
        if request.options.no_daemon {
            return local_reply(request, transport);
        }
        check_deadline(transport.deadline)?;
        if self.probed_api.is_none()
            && let ProbeOutcome::ShortCircuit(reply) =
                self.probe_router_capability(request, transport)?
        {
            return Ok(reply);
        }
        match self.probed_api {
            Some(BOARD_API) => {}
            Some(reported) => {
                return Err(coded!(
                    BoardApiMismatch,
                    "router board API is {reported}; client expects {BOARD_API}; restart trufflepig-system.service"
                )
                .into());
            }
            None => {
                return Err(coded!(
                    BoardApiMismatch,
                    "router board API is unknown; client expects {BOARD_API}; restart trufflepig-system.service"
                )
                .into());
            }
        }
        check_deadline(transport.deadline)?;
        self.dispatch_via_router(request, transport)
    }

    fn probe_router_capability(
        &mut self,
        request: &PreparedRequest<'_>,
        transport: &mut PreparedTransport<'_>,
    ) -> Result<ProbeOutcome> {
        let ping = ["system".to_owned(), "status".to_owned()];
        let mut status = match transport
            .gateway
            .request(&ping, request.context, transport.deadline)
        {
            Ok(status) => status,
            Err(error) => {
                return failed_request(request, transport, RequestDispatch::Preflight, error)
                    .map(ProbeOutcome::ShortCircuit);
            }
        };
        let mut recent = false;
        if status.is_none() {
            check_deadline(transport.deadline)?;
            let denied = local_access::denied_router_socket(
                transport.gateway,
                transport.runtime,
                transport.load,
            )?;
            check_deadline(transport.deadline)?;
            if let Some(error) = denied {
                return failed_request(request, transport, RequestDispatch::Preflight, error)
                    .map(ProbeOutcome::ShortCircuit);
            }
            recent = transport.runtime.is_some_and(|runtime| {
                tp_board_store::board_runtime_markers::board_router_recently_unavailable(
                    runtime,
                    SystemTime::now(),
                )
            });
            if !recent {
                check_deadline(transport.deadline)?;
                transport.gateway.ensure(transport.deadline);
                check_deadline(transport.deadline)?;
                status = match transport
                    .gateway
                    .request(&ping, request.context, transport.deadline)
                {
                    Ok(status) => status,
                    Err(error) => {
                        return failed_request(
                            request,
                            transport,
                            RequestDispatch::Preflight,
                            error,
                        )
                        .map(ProbeOutcome::ShortCircuit);
                    }
                };
            }
        }
        let Some(status) = status else {
            check_deadline(transport.deadline)?;
            if !recent && let Some(runtime) = transport.runtime {
                let _ = tp_board_store::board_runtime_markers::mark_board_router_unavailable(
                    runtime,
                    SystemTime::now(),
                );
            }
            return local_reply(request, transport).map(ProbeOutcome::ShortCircuit);
        };
        let (reported, database) = parse_probe(&status)?;
        self.probed_api = Some(reported);
        if reported != BOARD_API {
            return Err(coded!(
                BoardApiMismatch,
                concat!(
                    "router board API is {reported}; client expects {BOARD_API}; ",
                    "restart trufflepig-system.service"
                ),
                reported = reported,
                BOARD_API = BOARD_API
            )
            .into());
        }
        check_deadline(transport.deadline)?;
        if let Some(runtime) = transport.runtime {
            let _ =
                tp_board_store::board_runtime_markers::record_board_database(runtime, &database);
            tp_board_store::board_runtime_markers::clear_board_router_unavailable(runtime);
        }
        Ok(ProbeOutcome::Ready)
    }

    fn dispatch_via_router(
        &self,
        request: &PreparedRequest<'_>,
        transport: &mut PreparedTransport<'_>,
    ) -> Result<String> {
        match transport
            .gateway
            .request(request.forwarded, request.context, transport.deadline)
        {
            Ok(Some(reply)) => {
                if let Some(runtime) = transport.runtime {
                    tp_board_store::board_runtime_markers::clear_board_router_unavailable(runtime);
                }
                Ok(reply)
            }
            Ok(None) => {
                check_deadline(transport.deadline)?;
                let denied = local_access::denied_router_socket(
                    transport.gateway,
                    transport.runtime,
                    transport.load,
                )?;
                check_deadline(transport.deadline)?;
                if let Some(error) = denied {
                    return failed_request(request, transport, RequestDispatch::Preflight, error);
                }
                if let Some(runtime) = transport.runtime {
                    let _ = tp_board_store::board_runtime_markers::mark_board_router_unavailable(
                        runtime,
                        SystemTime::now(),
                    );
                }
                local_reply(request, transport)
            }
            Err(error) => failed_request(request, transport, RequestDispatch::Dispatched, error),
        }
    }
}

#[derive(Debug)]
struct BoardRequestDeadlineExpired;

impl std::fmt::Display for BoardRequestDeadlineExpired {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("board request deadline expired")
    }
}

impl std::error::Error for BoardRequestDeadlineExpired {}

fn check_deadline(deadline: &QueryDeadline) -> Result<()> {
    if deadline.expired() {
        return Err(coded!(TimedOut, "board request deadline expired")
            .caused_by(BoardRequestDeadlineExpired)
            .into());
    }
    Ok(())
}

fn is_request_deadline_expired(error: &BoardTransportError) -> bool {
    let mut current: Option<&(dyn StdError + 'static)> = Some(error);
    while let Some(cause) = current {
        if cause.is::<BoardRequestDeadlineExpired>() {
            return true;
        }
        current = cause.source();
    }
    false
}

fn failed_request(
    request: &PreparedRequest<'_>,
    transport: &mut PreparedTransport<'_>,
    dispatch: RequestDispatch,
    error: BoardTransportError,
) -> Result<String> {
    let board_request_attempted = dispatch == RequestDispatch::Dispatched;
    if let Some(timeout) = error.reply_timeout()
        && matches!(request.command, BoardCommand::Op(op) if !op.is_read_only() && !matches!(op.as_ref(), BoardOp::Feedback { .. }))
    {
        if !board_request_attempted {
            return Err(BoardPreflightTimeout {
                timeout: timeout.clone(),
            }
            .into());
        }
        let receipt_key = request_receipt_key(
            request.command,
            request.options,
            request.context,
            transport.load,
        )
        .ok()
        .flatten();
        return Err(AmbiguousBoardWriteTimeout {
            timeout: timeout.clone(),
            receipt_key,
        }
        .into());
    }
    if board_request_attempted
        && let Some(retry_after_ms) = board_admission_retry_after_ms(request.command, &error)
    {
        return Err(BoardAdmissionBusyAdvice {
            source: error.into_error_source(),
            retry_after_ms,
        }
        .into());
    }
    if is_feedback_command(request.command) {
        let config = (transport.load)()?;
        crate::unavailable_or_queue(
            request.command,
            request.options,
            request.context,
            &config,
            transport.spool,
            transport.deadline,
            error,
        )
    } else {
        Err(crate::schema_upgrade_advice(error))
    }
}

/// Returns a retry hint only for a typed refusal from the router Board queue.
fn board_admission_retry_after_ms(
    command: &BoardCommand,
    error: &BoardTransportError,
) -> Option<u64> {
    let BoardCommand::Op(op) = command else {
        return None;
    };
    if op.is_read_only() || matches!(op.as_ref(), BoardOp::Feedback { .. }) {
        return None;
    }

    if let Some(coded) = error.coded_error()
        && coded.code() == ErrorCode::DaemonBusy
        && let Some(retry) = router_board_queue_full_retry_after_ms(coded.message())
    {
        return Some(retry);
    }
    let mut current = StdError::source(error);
    while let Some(cause) = current {
        if let Some(coded) = cause.downcast_ref::<CodedError>()
            && coded.code() == ErrorCode::DaemonBusy
            && let Some(retry) = router_board_queue_full_retry_after_ms(coded.message())
        {
            return Some(retry);
        }
        current = cause.source();
    }
    None
}

/// Admission refusals cross the daemon boundary as coded text. Require every
/// field emitted by `AdmissionRefusal` before treating `daemon_busy` as proof
/// that a Board mutation was not dispatched.
fn router_board_queue_full_retry_after_ms(message: &str) -> Option<u64> {
    let field = |name| unique_admission_field(message, name);
    if field("pool")? != "router-board"
        || field("cause")? != "queue_full"
        || field("hint")? != "retry_with_bounded_backoff"
    {
        return None;
    }

    let depth = field("queue_depth")?.parse::<usize>().ok()?;
    let capacity = field("queue_capacity")?.parse::<usize>().ok()?;
    if capacity == 0 || depth != capacity {
        return None;
    }

    let retry_after_ms = field("retry_after_ms")?.parse::<u64>().ok()?;
    (retry_after_ms > 0).then_some(retry_after_ms)
}

fn unique_admission_field<'a>(message: &'a str, name: &str) -> Option<&'a str> {
    let mut values = message.split_ascii_whitespace().filter_map(|token| {
        let (field, value) = token.split_once('=')?;
        (field == name).then_some(value)
    });
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

#[derive(Debug)]
pub struct BoardAdmissionBusyAdvice {
    pub(crate) source: Box<dyn StdError + Send + Sync + 'static>,
    pub(crate) retry_after_ms: u64,
}

impl fmt::Display for BoardAdmissionBusyAdvice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            concat!(
                "{}; board_write_outcome=not_dispatched; this router queue refusal proves the ",
                "Board write was not applied; the bounded retry honors at least {} ms backoff; ",
                "if it still fails, a manual --no-daemon retry requires the same command/body and ",
                "actor/session, the exact router-published Board database, and database, ",
                "parent-directory, SQLite WAL/SHM write access within the filesystem sandbox; ",
                "no direct fallback occurs automatically"
            ),
            self.source, self.retry_after_ms
        )
    }
}

impl StdError for BoardAdmissionBusyAdvice {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(self.source.as_ref())
    }
}

/// How long a caller waits before resending a write whose preflight timed out.
const PREFLIGHT_RETRY_AFTER_MS: u32 = 2000;

#[derive(Debug)]
pub struct BoardPreflightTimeout {
    pub(crate) timeout: tp_runtime::daemon_transport::DaemonReplyTimeout,
}

impl fmt::Display for BoardPreflightTimeout {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            concat!(
                "{}; board_write_outcome=not_dispatched board_preflight=system_status ",
                "retry_after_ms={}; Board write was not sent; resend the same command after ",
                "retry_after_ms; if the router stays unresponsive, verify the same actor/session ",
                "and exact Board database before retrying with --no-daemon; local writes require ",
                "filesystem write access to the database and its parent directory (SQLite WAL/SHM ",
                "files), including sandbox permission when required outside the workspace"
            ),
            self.timeout, PREFLIGHT_RETRY_AFTER_MS
        )
    }
}

impl StdError for BoardPreflightTimeout {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.timeout)
    }
}

#[derive(Debug)]
pub struct AmbiguousBoardWriteTimeout {
    pub(crate) timeout: tp_runtime::daemon_transport::DaemonReplyTimeout,
    pub(crate) receipt_key: Option<BoardRequestKey>,
}

impl fmt::Display for AmbiguousBoardWriteTimeout {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}; board_write_outcome=unknown", self.timeout)?;
        if let Some(key) = self.receipt_key {
            write!(
                formatter,
                " request_key={key}; inspect with `board receipt {key}`"
            )?;
        } else {
            formatter.write_str("; no BoardChange receipt key is available for this operation")?;
        }
        formatter.write_str("; do not automatically replay this mutation")
    }
}

impl StdError for AmbiguousBoardWriteTimeout {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.timeout)
    }
}

fn request_receipt_key(
    command: &BoardCommand,
    options: &BoardArguments,
    context: &RequestContext,
    load: &mut dyn FnMut() -> Result<BoardConfig>,
) -> Result<Option<BoardRequestKey>> {
    let BoardCommand::Op(op) = command else {
        return Ok(None);
    };
    if !op.has_change_receipt() {
        return Ok(None);
    }
    let config = load()?;
    let actor = config.actor(context.client.as_deref(), context.session.as_deref())?;
    let mut request = BoardRequest::new(actor, op.as_ref().clone());
    request.origin = context.origin.clone();
    if options.board.agent_model.is_some() || options.board.agent_effort.is_some() {
        request.claims = Some(AgentClaims {
            model: options.board.agent_model.clone(),
            effort: options.board.agent_effort.clone(),
        });
    }
    Ok(Some(request.dedupe_key()?))
}

fn parse_probe(status: &str) -> Result<(u32, PathBuf)> {
    let status: serde_json::Value = serde_json::from_str(status).with_coded_context(|| {
        coded!(
            BoardApiMismatch,
            "router returned an invalid status; restart trufflepig-system.service"
        )
    })?;
    let api = status
        .get("board_api")
        .and_then(serde_json::Value::as_u64)
        .and_then(|api| u32::try_from(api).ok())
        .with_coded_context(|| {
            coded!(
                BoardApiMismatch,
                "router lacks board capability; restart trufflepig-system.service"
            )
        })?;
    let Some(path) = status.get("board_db").and_then(serde_json::Value::as_str) else {
        if let Some(detail) = status
            .get("board_error")
            .and_then(serde_json::Value::as_str)
        {
            return Err(coded!(BoardUnavailable, "router board error: {detail}").into());
        }
        return Err(coded!(
            BoardApiMismatch,
            "router omitted its database path; restart trufflepig-system.service"
        )
        .into());
    };
    let database = PathBuf::from(path);
    if !database.is_absolute() {
        return Err(coded!(BoardApiMismatch, "router database path is not absolute").into());
    }
    Ok((api, database))
}

fn local_reply(
    request: &PreparedRequest<'_>,
    transport: &mut PreparedTransport<'_>,
) -> Result<String> {
    check_deadline(transport.deadline)?;
    // A live router owns migration: feedback queues for it to import while
    // other operations run without migrating and refuse stale storage only.
    if transport
        .runtime
        .is_some_and(tp_runtime::daemon_transport::running)
    {
        if is_feedback_command(request.command) {
            check_deadline(transport.deadline)?;
            let config = (transport.load)()?;
            check_deadline(transport.deadline)?;
            return crate::unavailable_or_queue(
                request.command,
                request.options,
                request.context,
                &config,
                transport.spool,
                transport.deadline,
                coded!(BoardUnavailable, "router owns migration").into(),
            );
        }
        check_deadline(transport.deadline)?;
        let config = (transport.load)()?;
        check_deadline(transport.deadline)?;
        if let Some(runtime) = transport.runtime {
            tp_board_store::board_runtime_markers::validate_board_database(
                runtime,
                &config.db_path,
            )?;
        }
        check_deadline(transport.deadline)?;
        refuse_stale_storage_beside_router(request, &config, transport)?;
        return run_local(request, &config, transport);
    }
    check_deadline(transport.deadline)?;
    let config = (transport.load)()?;
    check_deadline(transport.deadline)?;
    if let Some(runtime) = transport.runtime {
        tp_board_store::board_runtime_markers::validate_board_database(runtime, &config.db_path)?;
    }
    run_local(request, &config, transport)
}

/// Opens read-only beside a live router, so missing or stale storage refuses
/// without creating or migrating it; current files proceed to the local run.
fn refuse_stale_storage_beside_router(
    request: &PreparedRequest<'_>,
    config: &BoardConfig,
    transport: &PreparedTransport<'_>,
) -> Result<()> {
    use tp_board_store::local_board::LocalBoard;
    check_deadline(transport.deadline)?;
    let timeout = transport.deadline.cap(std::time::Duration::from_secs(5));
    check_deadline(transport.deadline)?;
    let result = LocalBoard::open_read_with_timeout(config, timeout);
    check_deadline(transport.deadline)?;
    match result {
        Ok(_) => Ok(()),
        Err(error)
            if !config.db_path.exists() || LocalBoard::needs_writable_initialization(&error) =>
        {
            Err(coded!(BoardUnavailable, "router owns migration").into())
        }
        Err(error) => {
            let error = BoardTransportError::from(error);
            if local_access::is_storage_access_failure(&error) {
                return Err(local_access::storage_access_advice(
                    &error,
                    config,
                    transport.runtime,
                ));
            }
            crate::unavailable_or_queue(
                request.command,
                request.options,
                request.context,
                config,
                transport.spool,
                transport.deadline,
                error,
            )
            .map(|_| ())
        }
    }
}

fn run_local(
    request: &PreparedRequest<'_>,
    config: &BoardConfig,
    transport: &PreparedTransport<'_>,
) -> Result<String> {
    check_deadline(transport.deadline)?;
    match BoardHost::with_config(config.clone()).run(
        request.options,
        request.context,
        transport.deadline.clone(),
    ) {
        Ok(reply) => Ok(reply),
        Err(error)
            if local_access::is_storage_access_failure(&error)
                && !is_feedback_command(request.command) =>
        {
            Err(local_access::storage_access_advice(
                &error,
                config,
                transport.runtime,
            ))
        }
        Err(error) => crate::unavailable_or_queue(
            request.command,
            request.options,
            request.context,
            config,
            transport.spool,
            transport.deadline,
            error,
        ),
    }
}

fn is_feedback_command(command: &BoardCommand) -> bool {
    matches!(command, BoardCommand::Op(op) if matches!(op.as_ref(), BoardOp::Feedback { .. }))
}

#[cfg(test)]
mod tests;
