//! Durable plan coordination through the per-machine router and a typed backend.
//! The client reads bodies and normalizes text before socket or spool transport.
//! Fallback queues feedback and never migrates beside a live router;
//! ambiguous replies never replay writes.
#![warn(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::print_stdout,
    clippy::iter_over_hash_type
)]

#[macro_use]
extern crate tp_kernel;

pub mod board_render;
pub mod board_transport;
pub mod board_transport_error;
pub use board_transport::{board_backend, board_grammar, feedback_outbox};
#[cfg(test)]
pub(crate) mod board_test_support;
#[cfg(test)]
mod tests;

pub use board_backend::BoardHost;
pub use board_transport_error::BoardTransportError;

use board_grammar::{BoardArguments, BoardCommand};
use board_transport_error::Result;
use std::io::Read;
use tp_board_domain::board_protocol::{self, BoardOp, BoardRequest};
use tp_board_store::{board_config::BoardConfig, repo_identity};
use tp_kernel::coded_error::{CodedContext, CodedFailure, format_chain};
use tp_kernel::request_context::RequestContext;
use tp_runtime::query_deadline::QueryDeadline;

/// Captures stdin/file bodies and feedback identity once, including across retries.
pub fn prepare_client(options: &BoardArguments) -> Result<BoardArguments> {
    board_grammar::validate_before_body(options)?;
    let body = read_body(options)?;
    board_grammar::normalize_args(options, body.as_deref())
}

fn read_body(options: &BoardArguments) -> Result<Option<String>> {
    let Some(path) = &options.board.body else {
        return Ok(None);
    };
    let maximum = board_grammar::body_limit(options);
    let mut bytes = Vec::with_capacity(maximum.min(4096));
    if path.as_os_str() == "-" {
        std::io::stdin()
            .lock()
            .take((maximum + 1) as u64)
            .read_to_end(&mut bytes)
            .with_coded_context(|| coded!(InvalidBody, "cannot read stdin"))?;
    } else {
        std::fs::File::open(path)
            .with_coded_context(|| coded!(InvalidBody, "cannot open body file"))?
            .take((maximum + 1) as u64)
            .read_to_end(&mut bytes)
            .with_coded_context(|| coded!(InvalidBody, "cannot read body file"))?;
    }
    if bytes.len() > maximum {
        return Err(coded!(InvalidBody, "body exceeds {maximum} bytes").into());
    }
    let text =
        String::from_utf8(bytes).with_coded_context(|| coded!(InvalidBody, "body is not UTF-8"))?;
    Ok(Some(text))
}

/// Wait for a feedback repository or cwd lookup: up to 2 s within the caller's
/// deadline, and a 250 ms allowance once that deadline has expired.
pub(crate) fn feedback_lookup_wait(deadline: &QueryDeadline) -> std::time::Duration {
    if deadline.expired() {
        std::time::Duration::from_millis(250)
    } else {
        deadline.cap(std::time::Duration::from_secs(2))
    }
}

fn unavailable_or_queue(
    command: &BoardCommand,
    options: &BoardArguments,
    context: &RequestContext,
    config: &BoardConfig,
    spool: &std::path::Path,
    deadline: &QueryDeadline,
    error: BoardTransportError,
) -> Result<String> {
    let message = format_chain(&error);
    if domain_error(&error) {
        return Err(error);
    }
    if let BoardCommand::Op(op) = command
        && matches!(op.as_ref(), BoardOp::Feedback { .. })
    {
        let actor = config.actor(context.client.as_deref(), context.session.as_deref())?;
        let mut op = op.as_ref().clone();
        if let BoardOp::Feedback { metadata, plan, .. } = &mut op {
            let wait = feedback_lookup_wait(deadline);
            if let Ok(Some(registration)) =
                repo_identity::register_repository(&options.root, &actor.host, *plan, wait)
            {
                metadata.repo_key = Some(registration.repo_key);
            }
            enrich_feedback_cwd(metadata, &options.root, wait);
        }
        let mut request = BoardRequest::new(actor, op);
        request.origin = context.origin.clone();
        if options.board.agent_model.is_some() || options.board.agent_effort.is_some() {
            request.claims = Some(board_protocol::AgentClaims {
                model: options.board.agent_model.clone(),
                effort: options.board.agent_effort.clone(),
            });
        }
        let reply = feedback_outbox::queue(spool, &request)?;
        let budget = tp_runtime::output::OutputBudget::new(options.budget)?
            .with_format(options.output_format());
        return Ok(board_render::render_reply(&reply, &budget)?.text);
    }
    if error.classify_board_error() == Some(board_protocol::BoardErrorCode::SchemaNewer) {
        return Err(schema_upgrade_advice(error));
    }
    Err(coded!(BoardUnavailable, "{message}; run trufflepig system ensure").into())
}

/// Keeps typed schema refusals and their details; restarting cannot downgrade storage.
pub(crate) fn schema_upgrade_advice(error: BoardTransportError) -> BoardTransportError {
    if error.classify_board_error() != Some(board_protocol::BoardErrorCode::SchemaNewer) {
        return error;
    }
    let mut refusal = error.to_board_error();
    refusal.message.push_str("; upgrade trufflepig");
    refusal.into()
}

fn domain_error(error: &BoardTransportError) -> bool {
    if let Some(code) = error.classify_board_error() {
        return code.is_domain_answer();
    }
    if error.has_io_error_kind(|_| true) {
        return false;
    }
    if error.coded_error().is_some_and(is_domain_coded) {
        return true;
    }
    let mut current = std::error::Error::source(error);
    while let Some(cause) = current {
        if cause
            .downcast_ref::<tp_kernel::coded_error::CodedError>()
            .is_some_and(is_domain_coded)
        {
            return true;
        }
        current = cause.source();
    }
    false
}

fn is_domain_coded(coded: &tp_kernel::coded_error::CodedError) -> bool {
    use tp_kernel::coded_error::ErrorCode;
    let code = coded.code();
    code.as_str().starts_with("invalid_")
        || matches!(code, ErrorCode::BudgetTooSmall | ErrorCode::UnknownCommand)
}

/// Classifies relayed reply text the way the daemon client boundary types it.
#[cfg(test)]
fn domain_answer(message: &str) -> bool {
    domain_error(&BoardTransportError::from(
        tp_kernel::coded_error::relayed_error(message.to_owned()),
    ))
}

pub(crate) fn enrich_feedback_cwd(
    metadata: &mut board_protocol::FeedbackMetadata,
    directory: &std::path::Path,
    timeout: std::time::Duration,
) {
    metadata.cwd.clear();
    if let Ok(Some(root)) = repo_identity::repository_root(directory, timeout)
        && let Ok(directory) = directory.canonicalize()
        && let Ok(relative) = directory.strip_prefix(root)
    {
        metadata.cwd = if relative.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            relative.to_string_lossy().into_owned()
        };
    }
}
