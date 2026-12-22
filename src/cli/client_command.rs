//! Client dispatch with board capability state owned across retries.

use super::{
    Arguments, PathBuf, Result, board_api_probe, normalized_args, parse, semantic_commands,
    system_command, system_reply, system_routes, validate,
};
use crate::cli_errors::{CodedContext, ErrorCodeExt, is_local_spool_timeout, reply_timeout};
use tp_board::board_transport::board_client_transport::BoardClientTransport;
use tp_kernel::coded_error::ErrorCode;

pub(super) fn request_pending(
    args: &[String],
    context: &tp_kernel::request_context::RequestContext,
    no_daemon: bool,
    system_dir: impl FnOnce() -> Option<PathBuf>,
    deadline: tp_runtime::query_deadline::QueryDeadline,
) -> Result<String> {
    if no_daemon {
        anyhow::bail!(coded!(
            InvalidOptions,
            "board pending requires an existing router"
        ));
    }
    let directory = system_dir()
        .with_coded_context(|| coded!(BoardUnavailable, "no running router for pending notices"))?;
    anyhow::ensure!(
        !deadline.expired(),
        coded!(TimedOut, "board pending request deadline expired")
    );
    tp_runtime::daemon_transport::request_by(&directory, args, context, deadline)?
        .with_coded_context(|| coded!(BoardUnavailable, "no running router for pending notices"))
}

#[derive(Default)]
pub(super) struct ClientCommand {
    board: BoardClientTransport,
}

impl ClientCommand {
    #[expect(
        clippy::too_many_lines,
        reason = "single top-level CLI verb dispatch and retry routing"
    )]
    pub(super) fn run(
        &mut self,
        args: &[String],
        context: &tp_kernel::request_context::RequestContext,
        deadline: tp_runtime::query_deadline::QueryDeadline,
    ) -> Result<String> {
        if let Some(answer) = board_api_probe::probe_board_api(args) {
            return answer;
        }
        let options = parse(args)?;
        validate(&options)?;
        let verb = options
            .words
            .first()
            .map(String::as_str)
            .unwrap_or("status");
        if verb == "semantic-worker-serve" {
            return semantic_commands::serve_worker(&options);
        }
        if verb == "semantic" && options.words.get(1).is_some_and(|verb| verb == "worker") {
            return semantic_commands::worker_command(&options);
        }
        if verb == "ws" && options.words.get(1).is_some_and(|v| v == "discover") {
            return crate::workspace::discover_paths(&options.words[2..], options.budget);
        }
        if verb == "ws" && options.words.get(1).is_some_and(|v| v == "list") {
            return crate::workspace::list(&options);
        }
        if verb == "board-serve" {
            let address = options.board_listen_address();
            return Ok(tp_board_web::serve(address).map(|()| String::new())?);
        }
        if verb == "system-serve" {
            return crate::system::serve().map(|()| String::new());
        }
        if verb == "system" {
            return system_command(&options, context);
        }
        if verb == "board" && options.words.get(1).is_some_and(|word| word == "web") {
            let tp_board::board_grammar::BoardCommand::Web { target } =
                tp_board::board_grammar::parse(&options.board_arguments(), None)?
            else {
                unreachable!("web grammar produces a web command");
            };
            return Ok(tp_board_web::link(target.as_ref())?);
        }
        if verb == "board" && options.words.get(1).is_some_and(|word| word == "pending") {
            let tp_board::board_grammar::BoardCommand::Op(_) =
                tp_board::board_grammar::parse(&options.board_arguments(), None)?
            else {
                unreachable!("pending grammar produces an operation");
            };
            return request_pending(
                args,
                context,
                options.no_daemon,
                tp_runtime::runtime_paths::system_dir,
                deadline,
            );
        }
        if matches!(verb, "board" | "feedback") {
            let forwarded = super::board_request_bridge::board_forwarded_args(&options)?;
            let replay = parse(&forwarded)?;
            return Ok(self.board.run(
                &forwarded,
                &replay.board_arguments(),
                context,
                crate::system::ensure_by,
                &deadline,
            )?);
        }
        if options.no_cache {
            return super::direct_with_deadline(&options, context, &deadline);
        }
        if system_routes(&options, verb)
            && let Ok(root) = options.root.canonicalize()
            && let Ok(config) = crate::workspace::resolve(&options)
        {
            let (applied, root) = match config.as_ref() {
                Some(config) => (crate::workspace::apply_config(config, &options)?, root),
                None => {
                    let mut applied = options.clone();
                    let root = super::implicit_root::select(&mut applied, root)?;
                    (applied, root)
                }
            };
            let mut forwarded = normalized_args(&applied, &root);
            if config.is_some()
                && options.wait
                && !(verb == "semantic" && options.words.get(1).is_some_and(|c| c == "prepare"))
            {
                forwarded.push("--wait".into());
            }
            let routed = tp_runtime::daemon_transport::router_request_by(
                &forwarded,
                context,
                deadline.clone(),
            )
            .and_then(|reply| match reply {
                Some(reply) => Ok(Some(reply)),
                None if !deadline.expired() => {
                    let _ = crate::system::ensure_by(&deadline);
                    tp_runtime::daemon_transport::router_request_by(
                        &forwarded,
                        context,
                        deadline.clone(),
                    )
                }
                None => Ok(None),
            });
            match routed {
                Ok(Some(reply)) => {
                    return system_reply(&applied, &root, verb, config.as_ref(), reply);
                }
                Err(error) => {
                    let error: anyhow::Error = error.into();
                    if let Some(fallback_options) = index_cache_fallback_options(args, &error) {
                        return super::direct_with_deadline(&fallback_options, context, &deadline);
                    }
                    if let Some(fallback_options) = replaced_binary_read_options(&options, &error) {
                        return super::direct_with_deadline(&fallback_options, context, &deadline);
                    }
                    if !leaves_router_for_direct_execution(&error) {
                        return Err(error);
                    }
                }
                _ => {}
            }
        }
        super::direct_with_deadline(&options, context, &deadline)
    }

    pub(super) fn run_after_busy_exhaustion(
        &mut self,
        args: &[String],
        context: &tp_kernel::request_context::RequestContext,
        deadline: &tp_runtime::query_deadline::QueryDeadline,
    ) -> Option<Result<String>> {
        let options = local_path_show_fallback_options(args)?;
        Some(super::direct_with_deadline(&options, context, deadline))
    }
}

/// Whether a failed read can fall back to the local current-path reader.
pub(super) fn has_busy_fallback(args: &[String]) -> bool {
    local_path_show_fallback_options(args).is_some()
}

fn local_path_show_fallback_options(args: &[String]) -> Option<Arguments> {
    let mut options = parse(args).ok()?;
    validate(&options).ok()?;
    if options.words.first().is_none_or(|verb| verb != "show")
        || !options
            .words
            .get(1)
            .is_some_and(|target| tp_index::source::acquisition::is_current_path_target(target))
    {
        return None;
    }
    options.no_daemon = true;
    Some(options)
}

/// An unavailable owner, named in any layer or in relayed text, or a locally
/// expired spool wait leaves the router for direct execution; other router
/// errors remain answers.
fn leaves_router_for_direct_execution(error: &anyhow::Error) -> bool {
    is_local_spool_timeout(error) || ErrorCode::DaemonUnavailable.is_named_in(error)
}

/// Indexed retrievals retry without cache access; other reads run locally with
/// `--no-daemon`. Writes keep the refusal.
fn replaced_binary_read_options(options: &Arguments, error: &anyhow::Error) -> Option<Arguments> {
    if super::retry::RetryScope::for_options(options) != super::retry::RetryScope::Read
        || !ErrorCode::RouterBinaryReplaced.is_named_in(error)
    {
        return None;
    }
    let mut local = options.clone();
    if matches!(
        local.words.first().map(String::as_str),
        Some("search" | "refs" | "map")
    ) {
        local.no_cache = true;
        local.no_daemon = false;
    } else {
        local.no_daemon = true;
    }
    Some(local)
}

/// A cache refusal admits current-path reads or cache-free symbol lookup, unless
/// any layer reports a timeout.
fn index_cache_fallback_options(args: &[String], error: &anyhow::Error) -> Option<Arguments> {
    let timed_out = reply_timeout(error).is_some()
        || ErrorCode::TimedOut.is_anywhere_in(error)
        || ErrorCode::DaemonReplyTimeout.is_anywhere_in(error);
    if timed_out || !ErrorCode::IndexCacheUnavailable.is_anywhere_in(error) {
        return None;
    }
    let mut options = parse(args).ok()?;
    validate(&options).ok()?;
    if options.is_symbol_show() {
        options.no_cache = true;
        options.no_daemon = true;
        Some(options)
    } else {
        local_path_show_fallback_options(args)
    }
}

#[cfg(test)]
mod tests;
