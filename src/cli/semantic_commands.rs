//! Semantic preparation, gate, and inference worker command dispatch.
//! Without `feature = "semantic"`, commands fail cleanly with `semantic_unavailable`.

#[cfg(feature = "semantic")]
mod preparation_wait;
#[cfg(feature = "semantic")]
mod semantic_handlers;
#[cfg(test)]
mod tests;

use super::Arguments;
use crate::cli_errors::CodedContext;
use anyhow::{Context, Result, bail, ensure};
use std::path::Path;
use tp_kernel::request_context::RequestContext;
use tp_runtime::{
    output::OutputBudget, query_deadline::QueryDeadline, workspace_config::WorkspaceConfig,
};

#[cfg(feature = "semantic")]
pub(crate) type PreparationHandle = tp_index::semantic_preparation::PreparationManager;

#[cfg(not(feature = "semantic"))]
pub(crate) struct PreparationHandle;

#[cfg(not(feature = "semantic"))]
impl PreparationHandle {
    pub(crate) fn schedule(&self, _root: &Path, _cache: &Path) -> Result<()> {
        Ok(())
    }

    pub(crate) fn is_busy(&self) -> bool {
        false
    }
}

pub(crate) fn open_preparation(root: &Path) -> PreparationHandle {
    #[cfg(feature = "semantic")]
    {
        semantic_handlers::open_preparation(root)
    }
    #[cfg(not(feature = "semantic"))]
    {
        let _ = root;
        PreparationHandle
    }
}

pub(crate) fn schedule_pending(
    manager: &PreparationHandle,
    root: &Path,
    cache: &Path,
) -> Result<()> {
    #[cfg(feature = "semantic")]
    {
        semantic_handlers::schedule_pending(manager, root, cache)
    }
    #[cfg(not(feature = "semantic"))]
    {
        let _ = (manager, root, cache);
        Ok(())
    }
}

/// Handles a root-scoped `semantic` command.
pub(crate) fn local(
    root: &Path,
    cache: &Path,
    options: &Arguments,
    manager: Option<&PreparationHandle>,
) -> Result<String> {
    #[cfg(feature = "semantic")]
    {
        semantic_handlers::local(root, cache, options, manager)
    }
    #[cfg(not(feature = "semantic"))]
    {
        let _ = (root, cache, options, manager);
        Err(tp_index::semantic_runtime::unavailable().into())
    }
}

/// Handles a process-wide worker command before workspace/root discovery.
pub(crate) fn worker_command(options: &Arguments) -> Result<String> {
    #[cfg(feature = "semantic")]
    {
        semantic_handlers::worker_command(options)
    }
    #[cfg(not(feature = "semantic"))]
    {
        let _ = options;
        Err(tp_index::semantic_runtime::unavailable().into())
    }
}

/// Serves the hidden worker process without resolving a repository or workspace.
pub(crate) fn serve_worker(options: &Arguments) -> Result<String> {
    #[cfg(feature = "semantic")]
    {
        semantic_handlers::serve_worker(options)
    }
    #[cfg(not(feature = "semantic"))]
    {
        let _ = options;
        Err(tp_index::semantic_runtime::unavailable().into())
    }
}

/// Captures a prepared generation from a schedule response and waits outside a daemon request.
pub(crate) fn wait_for_schedule(
    root: &Path,
    cache: &Path,
    options: &Arguments,
    response: String,
) -> Result<String> {
    #[cfg(feature = "semantic")]
    {
        preparation_wait::wait_for_schedule(root, cache, options, response)
    }
    #[cfg(not(feature = "semantic"))]
    {
        let _ = (root, cache);
        if !options.wait || options.no_daemon {
            return Ok(response);
        }
        Err(tp_index::semantic_runtime::unavailable().into())
    }
}

/// Waits for each member after a workspace coordinator has returned schedules.
pub(crate) fn wait_for_workspace(
    config: &WorkspaceConfig,
    options: &Arguments,
    response: String,
) -> Result<String> {
    #[cfg(feature = "semantic")]
    {
        preparation_wait::wait_for_workspace(config, options, response)
    }
    #[cfg(not(feature = "semantic"))]
    {
        let _ = config;
        if !options.wait || options.no_daemon {
            return Ok(response);
        }
        Err(tp_index::semantic_runtime::unavailable().into())
    }
}

/// Executes semantic commands for the selected members of a workspace.
pub(crate) fn workspace(
    config: &WorkspaceConfig,
    options: &Arguments,
    context: &RequestContext,
    deadline: &QueryDeadline,
) -> Result<String> {
    #[cfg(feature = "semantic")]
    {
        semantic_handlers::workspace(config, options, context, deadline)
    }
    #[cfg(not(feature = "semantic"))]
    {
        let _ = (config, options, context, deadline);
        Err(tp_index::semantic_runtime::unavailable().into())
    }
}

/// Validates and runs `semantic-check MODEL_DIRECTORY [cuda DEVICE_ORDINAL]`.
pub(crate) fn semantic_check(options: &Arguments, budget: &OutputBudget) -> Result<String> {
    let path = options
        .words
        .get(1)
        .with_coded_context(|| coded!(Usage, "semantic-check MODEL_DIRECTORY"))?;
    match options.words.get(2).map(String::as_str) {
        None => {
            #[cfg(feature = "semantic")]
            {
                Ok(budget.render(&tp_semantic::run_gate(Path::new(path))?)?)
            }
            #[cfg(not(feature = "semantic"))]
            {
                let _ = (path, budget);
                Err(tp_index::semantic_runtime::unavailable().into())
            }
        }
        Some("cuda") => {
            ensure!(
                options.words.len() == 4,
                coded!(Usage, "semantic-check MODEL_DIRECTORY cuda DEVICE_ORDINAL")
            );
            let ordinal = options
                .words
                .get(3)
                .with_coded_context(|| {
                    coded!(Usage, "semantic-check MODEL_DIRECTORY cuda DEVICE_ORDINAL")
                })?
                .parse::<i32>()
                .context("invalid CUDA device ordinal")?;
            #[cfg(feature = "semantic")]
            {
                Ok(budget.render(&tp_semantic::run_gpu_gate(
                    Path::new(path),
                    tp_semantic::SemanticProviderConfig::cuda(ordinal),
                )?)?)
            }
            #[cfg(not(feature = "semantic"))]
            {
                let _ = (path, ordinal, budget);
                Err(tp_index::semantic_runtime::unavailable().into())
            }
        }
        Some(provider) => bail!(coded!(
            Usage,
            "semantic-check MODEL_DIRECTORY [cuda DEVICE_ORDINAL] (got {provider})"
        )),
    }
}
