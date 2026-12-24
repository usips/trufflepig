//! `semantic prepare --wait`: waits in the client, so no daemon request stays open.

use super::super::Arguments;
use crate::cli_errors::CodedContext;
use crate::workspace;
use crate::workspace::workspace_discovery::WorkspaceMembers;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;
use tp_index::semantic_preparation;
use tp_runtime::{output::OutputBudget, workspace_config::WorkspaceConfig};

/// Longest `semantic prepare --wait` waits for one root.
const WAIT_LIMIT: Duration = Duration::from_secs(3600);
/// Pause between checks for the first published index.
const INDEX_POLL: Duration = Duration::from_millis(100);

/// Captures a prepared generation from a schedule response and waits outside a daemon request.
pub(crate) fn wait_for_schedule(
    root: &Path,
    cache: &Path,
    options: &Arguments,
    response: String,
) -> Result<String> {
    if !options.wait || options.no_daemon {
        return Ok(response);
    }
    let scheduled: Value = serde_json::from_str(&response)?;
    let generation = scheduled["captured_generation"].as_i64();
    let waited = wait_until_terminal(root, cache, generation)?;
    Ok(OutputBudget::new(options.budget)?.render(&serde_json::to_value(waited)?)?)
}

/// Waits for each member after a workspace coordinator has returned schedules.
pub(crate) fn wait_for_workspace(
    config: &WorkspaceConfig,
    options: &Arguments,
    response: String,
) -> Result<String> {
    if !options.wait || options.no_daemon {
        return Ok(response);
    }
    let mut value: Value = serde_json::from_str(&response)?;
    let statuses = value
        .get("members")
        .and_then(Value::as_array)
        .context("semantic workspace response omitted members")?;
    let mut waited = Vec::with_capacity(statuses.len());
    for member in statuses {
        let name = member["member"]
            .as_str()
            .context("semantic workspace response omitted member")?;
        let configured = config
            .member_roots(&options.root.canonicalize()?)?
            .into_iter()
            .find(|candidate| candidate.name() == name)
            .with_coded_context(|| coded!(InvalidMember, "member is not configured: {name}"))?;
        let root = configured.root.clone();
        let cache = workspace::member_cache(&configured, options.cache.as_deref())?;
        let generation = member["captured_generation"].as_i64().or_else(|| {
            member
                .get("preparation")
                .and_then(|status| status["generation"].as_i64())
        });
        if generation.is_some() || member["status"] == "waiting_for_index" {
            waited.push(json!({
                "member": member["member"].clone(),
                "status": wait_until_terminal(&root, &cache, generation)?,
            }));
        }
    }
    value["waited"] = Value::Array(waited);
    Ok(OutputBudget::new(options.budget)?.render(&value)?)
}

pub(super) fn wait_until_terminal(
    root: &Path,
    cache: &Path,
    generation: Option<i64>,
) -> Result<semantic_preparation::PreparationWait> {
    let started = std::time::Instant::now();
    // A request stored before the first publication names no generation yet.
    let mut generation = generation;
    let generation = loop {
        if let Some(generation) = generation {
            break generation;
        }
        generation = semantic_preparation::published_generation(root, cache)?;
        if generation.is_none() {
            ensure!(
                tp_runtime::daemon_transport::running(cache) && started.elapsed() < WAIT_LIMIT,
                coded!(
                    PreparationUnavailable,
                    "the daemon stopped before it published an index; the request stays stored"
                )
            );
            std::thread::sleep(INDEX_POLL);
        }
    };
    loop {
        let mut waited =
            semantic_preparation::wait_timeout(root, cache, generation, Duration::from_secs(1))?;
        if waited.status.error.as_deref() != Some("preparation_wait_timeout") {
            return Ok(waited);
        }
        if !tp_runtime::daemon_transport::running(cache) || started.elapsed() >= WAIT_LIMIT {
            waited.state = semantic_preparation::PreparationState::Failed;
            waited.status.state = semantic_preparation::PreparationState::Failed;
            waited.status.error = Some(
                if started.elapsed() >= WAIT_LIMIT {
                    "preparation_wait_deadline"
                } else {
                    "preparation_daemon_stopped"
                }
                .into(),
            );
            return Ok(waited);
        }
    }
}
