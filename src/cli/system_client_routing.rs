//! System command routing and reply waits on the client.

use super::{
    Arguments, OutputBudget, Path, Result, cache_base, cache_path, semantic_commands,
    wait_for_history,
};

/// Routes a verb through the system daemon unless it must run locally.
pub(super) fn system_routes(options: &Arguments, verb: &str) -> bool {
    if options.no_daemon
        || matches!(
            verb,
            "serve"
                | "history-serve"
                | "workspace-serve"
                | "system-serve"
                | "system"
                | "ws"
                | "stop"
                | "index"
                | "init"
                | "semantic-check"
        )
    {
        return false;
    }
    !(verb == "semantic"
        && options
            .words
            .get(1)
            .is_some_and(|command| command == "status"))
}

/// Handles the `system` verb against the per-user routing daemon.
pub(super) fn system_command(
    options: &Arguments,
    context: &tp_kernel::request_context::RequestContext,
) -> Result<String> {
    let render = |json: &str| -> Result<String> {
        Ok(OutputBudget::new(options.budget)?
            .render(&serde_json::from_str::<serde_json::Value>(json)?)?)
    };
    match options.words.get(1).map(String::as_str) {
        Some("ensure") => {
            crate::system::ensure()?;
            render("{\"status\":\"ok\"}")
        }
        Some("stop") => render(&crate::system::stop()?),
        Some("dir") => match tp_runtime::runtime_paths::system_dir() {
            Some(dir) => Ok(format!("{}\n", dir.display())),
            None => anyhow::bail!(coded!(SystemUnavailable, "no runtime dir")),
        },
        Some("prune") => {
            let report = crate::system::sweep::sweep(
                &cache_base()?,
                std::env::var_os("HOME")
                    .map(std::path::PathBuf::from)
                    .as_deref(),
                std::time::SystemTime::now(),
                crate::system::sweep::SWEEP_GRACE,
            );
            render(&serde_json::to_string(&report)?)
        }
        None | Some("status") => {
            let ping = vec!["system".to_owned(), "status".to_owned()];
            let status = if tp_runtime::daemon_transport::router_request(&ping, context)
                .ok()
                .flatten()
                .is_some()
            {
                "ok"
            } else {
                "not_running"
            };
            render(&format!("{{\"status\":\"{status}\"}}"))
        }
        Some(other) => {
            anyhow::bail!(coded!(
                Usage,
                "system status | system ensure | system stop | system prune | system dir (got {other})"
            ))
        }
    }
}

/// Applies to a system-routed reply the waits a local route would have run.
pub(super) fn system_reply(
    options: &Arguments,
    root: &Path,
    verb: &str,
    config: Option<&tp_runtime::workspace_config::WorkspaceConfig>,
    reply: String,
) -> Result<String> {
    if let Some(config) = config {
        if options.wait
            && verb == "semantic"
            && options
                .words
                .get(1)
                .is_some_and(|command| command == "prepare")
        {
            return semantic_commands::wait_for_workspace(config, options, reply);
        }
        return Ok(reply);
    }
    let reply = wait_for_history(root, options, reply)?;
    if verb == "semantic" {
        let cache = cache_path(root, options.cache.as_deref())?;
        semantic_commands::wait_for_schedule(root, &cache, options, reply)
    } else {
        Ok(reply)
    }
}
