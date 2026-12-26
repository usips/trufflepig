//! Local dispatch against published live and captured historical identities.
use super::{Arguments, emission, validate};
#[cfg(test)]
use crate::cli_errors::is_index_warming;
use crate::cli_errors::{
    CodedContext, ErrorCodeExt, classify_deadline, is_index_cache_unavailable,
};
use anyhow::{Result, bail};
use std::path::Path;
use tp_index::{
    IndexError,
    store::{IndexProgressPhase, Store, index_cache_unavailable, preflight_results_cache},
};
use tp_kernel::coded_error::CodedFailure;
use tp_runtime::{output::OutputBudget, query_deadline::QueryDeadline};

mod standalone_worktree_reads;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub fn local(
    root: &Path,
    cache: &Path,
    options: &Arguments,
    daemon_running: bool,
) -> Result<String> {
    let context = super::request_context(options)?;
    local_with_context(root, cache, options, daemon_running, &context)
}

pub(crate) fn local_with_context(
    root: &Path,
    cache: &Path,
    options: &Arguments,
    daemon_running: bool,
    context: &tp_kernel::request_context::RequestContext,
) -> Result<String> {
    local_with_session(
        root,
        cache,
        options,
        daemon_running,
        &mut tp_index::semantic_runtime::SemanticSession::default(),
        context,
        None,
        None,
        &QueryDeadline::start(),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal single-root dispatch threads borrowed daemon and session state"
)]
pub(super) fn local_with_session(
    root: &Path,
    cache: &Path,
    options: &Arguments,
    daemon_running: bool,
    session: &mut tp_index::semantic_runtime::SemanticSession,
    context: &tp_kernel::request_context::RequestContext,
    log_queue: Option<&crate::diagnostics::DiagnosticQueue>,
    preparation_manager: Option<&super::semantic_commands::PreparationHandle>,
    deadline: &QueryDeadline,
) -> Result<String> {
    let initializations = tp_index::semantic_runtime::model_initializations();
    let started = std::time::Instant::now();
    let result = local_dispatch(
        root,
        cache,
        options,
        daemon_running,
        session,
        context,
        log_queue,
        preparation_manager,
        deadline,
    );
    let result = match result {
        Err(error) if options.is_symbol_show() => {
            let error = classify_deadline(deadline, error);
            if !tp_kernel::coded_error::ErrorCode::TimedOut.is_anywhere_in(&error)
                && is_index_cache_unavailable(&error)
            {
                super::stateless_dispatch::run_fallback(root, cache, options, deadline, &error)
            } else {
                Err(error)
            }
        }
        result => result,
    };
    let unexpected =
        tp_index::semantic_runtime::model_initializations().saturating_sub(initializations);
    if unexpected > 0
        && options.diagnostics != "off"
        && !options.sem
        && options
            .words
            .first()
            .is_none_or(|verb| verb != "semantic-check")
    {
        let mut event = crate::diagnostics::RequestEvent::new(
            context.clone(),
            emission::operation(options),
            crate::diagnostics::Outcome::Failure,
        );
        event.stage = crate::diagnostics::EventStage::Maintenance;
        event.probes.push(tp_index::probes::ProbeResult {
            name: tp_index::probes::ProbeName::ModelInitialization,
            outcome: tp_index::probes::ProbeOutcome::Failed,
            checked: unexpected as usize,
            drifted: 0,
            unverified: 0,
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
        if let Some(queue) = log_queue {
            queue.record(event);
        } else {
            crate::diagnostics::best_effort_record(
                cache,
                emission::diagnostics_mode(options),
                event,
            );
        }
    }
    result
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal single-root verb dispatcher threads borrowed daemon and session state"
)]
#[expect(
    clippy::too_many_lines,
    reason = "single exhaustive local CLI verb dispatch match"
)]
fn local_dispatch(
    root: &Path,
    cache: &Path,
    options: &Arguments,
    daemon_running: bool,
    session: &mut tp_index::semantic_runtime::SemanticSession,
    context: &tp_kernel::request_context::RequestContext,
    log_queue: Option<&crate::diagnostics::DiagnosticQueue>,
    preparation_manager: Option<&super::semantic_commands::PreparationHandle>,
    deadline: &QueryDeadline,
) -> Result<String> {
    validate(options)?;
    session.set_no_daemon(options.no_daemon);
    if options.root.canonicalize()? != root {
        bail!(coded!(
            InvalidRoot,
            "daemon cache belongs to another repository"
        ));
    }
    let budget = OutputBudget::new(options.budget)?;
    let page_budget = OutputBudget::new(options.budget)?.with_format(options.output_format());
    let verb = options
        .words
        .first()
        .map(String::as_str)
        .unwrap_or("status");
    let bounded_read = matches!(
        verb,
        "search" | "refs" | "map" | "show" | "more" | "ctx" | "status" | "doctor"
    );
    if bounded_read && deadline.expired() {
        bail!(coded!(TimedOut, "query deadline expired"));
    }
    if verb == "show"
        && let Some(target) = tp_index::source::acquisition::show_target(&options.words)
        && tp_index::source::acquisition::is_current_path_target(&target)
    {
        let side = options
            .side
            .as_deref()
            .map(tp_index::source::SourceSide::parse)
            .transpose()?;
        if side.is_some() {
            bail!(coded!(
                InvalidSide,
                "current path reads have no historical side"
            ));
        }
        if deadline.expired() {
            bail!(coded!(TimedOut, "query deadline expired"));
        }
        let mut reader = tp_index::source::acquisition::CurrentPathReader::open(root, None)?;
        if !options.no_cache {
            reader = reader.with_index_hints(cache, deadline);
        }
        if deadline.expired() {
            bail!(coded!(TimedOut, "query deadline expired"));
        }
        let origin = tp_index::search::InvocationDirectory::root();
        return super::current_paths::render(options, deadline, &serde_json::json!({}), |target| {
            if options.is_path_batch() && options.root.canonicalize()? != root {
                bail!(coded!(InvalidRoot, "selected repository root changed"));
            }
            reader
                .acquire(target, side, &origin)
                .map_err(|error| error.classify_deadline(deadline).into())
        });
    }
    if verb == "semantic" {
        return super::semantic_commands::local(root, cache, options, preparation_manager);
    }
    if verb == "semantic-check" {
        return super::semantic_commands::semantic_check(options, &budget);
    }
    if options.no_cache && super::stateless_dispatch::eligible(options) {
        return super::stateless_dispatch::run(root, cache, options, deadline);
    }
    if options.no_daemon
        && super::stateless_dispatch::eligible(options)
        && let Err(error) = preflight_results_cache(cache, Some(deadline))
    {
        let error = classify_deadline(deadline, error.into());
        return if is_index_cache_unavailable(&error) {
            super::stateless_dispatch::run_fallback(root, cache, options, deadline, &error)
        } else {
            Err(error)
        };
    }
    let (mut store, mut parent_fallback) =
        if matches!(verb, "show" | "more" | "ctx" | "search" | "refs" | "map") {
            read_store(root, cache, options, daemon_running, deadline)?
        } else if verb == "status" {
            let store = match Store::open_read(root, cache, deadline.clone())
                .map_err(|error| classify_index_error(deadline, error))
            {
                Err(error) if tp_index::store::is_index_warming(&error) => {
                    if deadline.expired() {
                        bail!(coded!(TimedOut, "query deadline expired"));
                    }
                    return warming_status(root, cache, &budget);
                }
                Err(error) if tp_index::store::is_index_cache_unavailable(&error) => {
                    return Err(index_cache_unavailable(cache, error).into());
                }
                opened => opened?,
            };
            (store, None)
        } else if verb == "doctor" {
            let store = match Store::open_read(root, cache, deadline.clone())
                .map_err(|error| classify_index_error(deadline, error))
            {
                Ok(store) => store,
                Err(error) if tp_index::store::is_index_warming(&error) => {
                    Store::unpublished(root, cache)?.with_query_deadline(deadline.clone())
                }
                Err(error) => return Err(index_cache_unavailable(cache, error).into()),
            };
            (store, None)
        } else if matches!(
            verb,
            "hist" | "diff" | "blame" | "hist-status" | "hist-index"
        ) || (verb == "since" && !options.uncommitted)
        {
            // History reads never create or write the index; `since
            // --uncommitted` keeps the writer below because it reindexes.
            let store = match Store::open_read(root, cache, deadline.clone())
                .map_err(|error| classify_index_error(deadline, error))
            {
                Ok(store) => store,
                Err(error) if tp_index::store::is_index_warming(&error) => {
                    Store::unpublished(root, cache)?.with_query_deadline(deadline.clone())
                }
                Err(error) => return Err(index_cache_unavailable(cache, error).into()),
            };
            (store, None)
        } else {
            (Store::open(root, cache)?, None)
        };
    let argument = || {
        options
            .words
            .get(1)
            .map(String::as_str)
            .with_coded_context(|| coded!(Usage, "command requires an explicit argument"))
    };
    if matches!(
        verb,
        "hist-index" | "hist-status" | "hist" | "since" | "diff" | "blame"
    ) {
        let history_cache = options
            .resolved_history_cache
            .clone()
            .map(Ok)
            .unwrap_or_else(|| {
                tp_history::history_worker::resolve_cache(
                    root,
                    options.cache.as_deref(),
                    options.history_cache.as_deref(),
                )
            })?;
        let mut history = tp_history::History::open(root, &history_cache)?;
        if options.no_daemon && verb == "hist" {
            history.index()?;
        }
        return match verb {
            "hist-status" => Ok(budget.render(&history.status()?)?),
            "hist-index" => {
                if options.no_daemon || options.wait {
                    let mut status = history.index()?;
                    while options.wait && status["complete"] == false && status["failure"].is_null()
                    {
                        status = history.index()?;
                    }
                    Ok(budget.render(&status)?)
                } else {
                    let status = history.schedule()?;
                    tp_history::history_worker::start(root, &history_cache)?;
                    Ok(budget.render(&status)?)
                }
            }
            "hist" => Ok(history.hist(&mut store, argument()?, &budget)?),
            "since" => Ok(history.since(
                &mut store,
                argument()?,
                options.words.get(2).map(String::as_str),
                options.uncommitted,
                &budget,
            )?),
            "diff" => {
                Ok(history.diff(&mut store, argument()?, options.target.as_deref(), &budget)?)
            }
            "blame" => Ok(history.blame(
                &mut store,
                argument()?,
                options.raw,
                options.ignore_revs_file.as_deref(),
                &budget,
            )?),
            _ => unreachable!(),
        };
    }
    if matches!(verb, "session" | "audit" | "forget-logs") {
        let diagnostics =
            crate::diagnostics::DiagnosticStore::open(cache, emission::diagnostics_mode(options))?;
        return match verb {
            "session" => match argument()? {
                "start" => Ok(budget.render(&diagnostics.start_session(&mut store)?)?),
                "end" => {
                    let report = diagnostics.end_session(
                        &mut store,
                        options
                            .words
                            .get(2)
                            .with_coded_context(|| coded!(Usage, "session end ID"))?,
                    )?;
                    Ok(budget.render(&report).or_else(|_| budget.render(&serde_json::json!({
                        "session":report["session"],"status":report["status"],
                        "before_generation":report["before_generation"],"after_generation":report["after_generation"],
                        "changed_files":report["changes"].as_array().map_or(0,Vec::len),
                        "changes_truncated":report["changes_truncated"],
                        "overlapping_observation":report["overlapping_observation"],
                        "details":"audit SESSION_ID", "output_truncated":true
                    })))?)
                }
                _ => bail!(coded!(Usage, "session start | session end ID")),
            },
            "audit" => diagnostics.render_audit(&budget, options.words.get(1).map(String::as_str)),
            "forget-logs" => {
                diagnostics.forget()?;
                Ok(budget.render(&serde_json::json!({"status":"forgotten"}))?)
            }
            _ => unreachable!(),
        };
    }
    let response = match verb {
        "index"|"init"=>{let coverage=store.index()?;budget.render(&serde_json::json!({"generation":store.generation()?,"coverage":coverage})).map_err(Into::into)},
        "doctor"=>budget.render(&tp_index::probes::doctor(&store, cache, session)?).map_err(Into::into),
        "status"=>budget.render(&serde_json::json!({"generation":store.generation()?,"coverage":store.coverage()?,"semantic_feature":cfg!(feature="semantic"),"tokenizer":"o200k_base"})).map_err(Into::into),
        "show"=>standalone_worktree_reads::show_read(root,cache,store,parent_fallback.take(),options,&page_budget,deadline),
        "more"=>standalone_worktree_reads::more_read(&store,argument()?,options.limit,&page_budget),
        "ctx"=>standalone_worktree_reads::context_read(root,cache,&store,argument()?,deadline,&budget),
        "search" | "refs" | "map" => {
            standalone_worktree_reads::retrieve_read(root,cache,&store,parent_fallback.take(),verb,options,session,context,log_queue,preparation_manager,&page_budget,deadline)
        }
        _ => bail!(coded!(InvalidCommand, "unknown command {verb}; use search for queries")),
    };
    let response = response.map_err(|error| classify_deadline(deadline, error))?;
    if bounded_read && deadline.expired() {
        bail!(coded!(TimedOut, "query deadline expired"));
    }
    Ok(response)
}

/// Opens a query-only store and reconciles index-backed local reads within the
/// request deadline. Eligible linked-worktree reads try their verified parent first.
fn read_store(
    root: &Path,
    cache: &Path,
    options: &Arguments,
    daemon_running: bool,
    deadline: &QueryDeadline,
) -> Result<(Store, Option<crate::workspace::ParentFallback>)> {
    let verb = options.words.first().map_or("status", String::as_str);
    if matches!(verb, "search" | "refs" | "map" | "show") {
        preflight_results_cache(cache, Some(deadline))
            .map_err(|error| classify_index_error(deadline, error))?;
    }
    let reads_without_index = standalone_worktree_reads::can_read_without_index(options);
    let opened = Store::open_read(root, cache, deadline.clone())
        .map_err(|error| classify_index_error(deadline, error));
    let (opened_store, open_error) = match opened {
        Ok(store) => (Some(store), None),
        Err(error) => {
            if reads_without_index
                && (tp_index::store::is_index_warming(&error)
                    || tp_index::store::is_index_cache_unavailable(&error)
                    || tp_index::store::is_index_cannot_open(&error))
            {
                return Ok((
                    Store::unpublished(root, cache)?.with_query_deadline(deadline.clone()),
                    None,
                ));
            }
            (None, Some(error))
        }
    };

    let mut parent_view = open_error
        .as_ref()
        .and_then(|error| try_standalone_parent(root, cache, options, error, deadline));
    if !options.no_daemon
        && let Some(view) = parent_view.take()
    {
        return Ok((view.store, Some(view.fallback)));
    }

    let query_needs_fresh_local_index = matches!(verb, "search" | "refs" | "map")
        || verb == "show"
            && tp_index::source::acquisition::show_target(&options.words)
                .is_some_and(|target| target.starts_with("sym:"));
    let open_error_can_reconcile = open_error.as_ref().is_some_and(|error| {
        tp_index::store::is_index_warming(error)
            || tp_index::store::is_index_cache_unavailable(error)
            || tp_index::store::is_index_cannot_open(error)
    });
    let needs_reconcile = !reads_without_index
        && ((query_needs_fresh_local_index && opened_store.is_some()) || open_error_can_reconcile);
    if deadline.expired() {
        bail!(coded!(TimedOut, "query deadline expired"));
    }
    let reconciles = if !needs_reconcile || daemon_running {
        false
    } else if options.no_daemon {
        true
    } else {
        !tp_runtime::daemon_transport::running_by(cache, deadline)?
    };
    if reconciles {
        let preserve_parent_response = verb == "show"
            && tp_index::source::acquisition::show_target(&options.words)
                .is_some_and(|target| target.starts_with("sym:"));
        return reconcile_inline(
            root,
            cache,
            deadline,
            opened_store,
            parent_view,
            preserve_parent_response,
        );
    }

    if opened_store.is_none()
        && let Some(view) = parent_view.take()
    {
        return Ok((view.store, Some(view.fallback)));
    }
    match opened_store {
        Some(store) => Ok((store, None)),
        None => Err(index_cache_unavailable(
            cache,
            open_error.unwrap_or_else(|| {
                IndexError::Coded(coded!(
                    IndexCacheUnavailable,
                    "index store could not be opened"
                ))
            }),
        )
        .into()),
    }
}

fn classify_index_error(deadline: &QueryDeadline, error: IndexError) -> IndexError {
    let error = error.classify_deadline(deadline);
    if deadline.expired() && !tp_kernel::coded_error::ErrorCode::TimedOut.matches(&error) {
        error
            .wrap_coded(|| coded!(TimedOut, "query deadline expired"))
            .into()
    } else {
        error
    }
}

fn classify_query_error(deadline: &QueryDeadline, error: anyhow::Error) -> anyhow::Error {
    let error = classify_deadline(deadline, error);
    if deadline.expired() && !tp_kernel::coded_error::ErrorCode::TimedOut.is_code_of(&error) {
        error.with_coded_context(|| coded!(TimedOut, "query deadline expired"))
    } else {
        error
    }
}

fn reconcile_inline(
    root: &Path,
    cache: &Path,
    deadline: &QueryDeadline,
    own_view: Option<Store>,
    mut parent_view: Option<crate::workspace::ParentIndexView>,
    preserve_parent_response: bool,
) -> Result<(Store, Option<crate::workspace::ParentFallback>)> {
    if deadline.expired() {
        bail!(coded!(TimedOut, "query deadline expired"));
    }
    let maintenance = tp_index::store::inline_maintenance_deadline(deadline);
    if own_view.is_none()
        && let Some(parent) = parent_view.as_ref()
    {
        let _ = tp_index::store::ensure_seeded_within(
            parent.store.index_cache(),
            root,
            cache,
            &maintenance,
            deadline,
        );
        if deadline.expired() {
            bail!(coded!(TimedOut, "query deadline expired"));
        }
    }

    if maintenance.expired() {
        return available_or_warming(
            root,
            cache,
            own_view,
            parent_view,
            "inline maintenance budget is exhausted",
        );
    }

    let mut writer = match Store::open_for_reconcile(root, cache, maintenance.clone()) {
        Ok(writer) => writer,
        Err(error) if maintenance_slice_ended(&maintenance, deadline, &error) => {
            return available_or_warming(
                root,
                cache,
                own_view,
                parent_view,
                "inline maintenance budget expired before publication",
            );
        }
        Err(error)
            if (tp_index::store::is_index_warming(&error)
                || tp_index::store::is_index_cache_unavailable(&error))
                && (own_view.is_some() || parent_view.is_some()) =>
        {
            return available_or_warming(
                root,
                cache,
                own_view,
                parent_view,
                "inline maintenance could not acquire a writable view",
            );
        }
        Err(error) => return Err(index_cache_unavailable(cache, error).into()),
    };

    let attempt = if own_view.is_some() || parent_view.is_some() {
        writer.index_available_until(maintenance.clone())
    } else {
        writer.index_until(maintenance.clone())
    };
    match attempt {
        Ok(Some(_)) => {
            if preserve_parent_response && let Some(view) = parent_view.take() {
                return Ok((view.store, Some(view.fallback)));
            }
            let store = Store::open_read(root, cache, deadline.clone())
                .map_err(|error| classify_index_error(deadline, error))?;
            Ok((store, None))
        }
        Ok(None) => available_or_warming(
            root,
            cache,
            own_view,
            parent_view,
            "index preparation is still in progress or another writer holds the lease",
        ),
        Err(error) if maintenance_slice_ended(&maintenance, deadline, &error) => {
            available_or_warming(
                root,
                cache,
                own_view,
                parent_view,
                "inline maintenance budget expired before publication",
            )
        }
        Err(error)
            if tp_index::store::is_index_warming(&error)
                && (own_view.is_some() || parent_view.is_some()) =>
        {
            available_or_warming(
                root,
                cache,
                own_view,
                parent_view,
                "inline maintenance could not acquire a writable view",
            )
        }
        Err(error) => Err(index_cache_unavailable(cache, error).into()),
    }
}

fn maintenance_slice_ended(
    maintenance: &QueryDeadline,
    original: &QueryDeadline,
    error: &IndexError,
) -> bool {
    tp_kernel::coded_error::ErrorCode::TimedOut.matches(error)
        && !original.expired()
        && maintenance.expired()
}

fn available_or_warming(
    root: &Path,
    cache: &Path,
    own_view: Option<Store>,
    parent_view: Option<crate::workspace::ParentIndexView>,
    reason: &str,
) -> Result<(Store, Option<crate::workspace::ParentFallback>)> {
    if let Some(store) = own_view {
        return Ok((store, None));
    }
    if let Some(view) = parent_view {
        return Ok((view.store, Some(view.fallback)));
    }
    Err(index_warming_error(root, cache, reason))
}

fn index_warming_error(root: &Path, cache: &Path, reason: &str) -> anyhow::Error {
    match tp_index::store::read_index_progress(root, cache) {
        Some(progress) => {
            let phase = match progress.phase {
                IndexProgressPhase::Scanning => "scanning",
                IndexProgressPhase::Finalizing => "finalizing",
                IndexProgressPhase::MaintenanceRequired => "maintenance_required",
            };
            anyhow::anyhow!(coded!(
                IndexWarming,
                "{reason}; progress phase={phase}, completed_files={}, reused_files={}, maintenance_required={}; {}; run `trufflepig index` to finish",
                progress.completed_files,
                progress.reused_files,
                progress.maintenance_required,
                progress.description()
            ))
        }
        None => anyhow::anyhow!(coded!(
            IndexWarming,
            "{reason}; no retained checkpoint progress; run `trufflepig index` to build the index"
        )),
    }
}

fn try_standalone_parent(
    root: &Path,
    cache: &Path,
    options: &Arguments,
    error: &IndexError,
    deadline: &QueryDeadline,
) -> Option<crate::workspace::ParentIndexView> {
    if deadline.expired() {
        return None;
    }
    if !standalone_worktree_reads::can_use_parent(options, error) {
        return None;
    }
    crate::workspace::standalone_parent_view(root, cache, deadline)
}

/// `status` of an unpublished index without opening a writer or creating cache files.
fn warming_status(root: &Path, cache: &Path, budget: &OutputBudget) -> Result<String> {
    let index_progress = tp_index::store::read_index_progress(root, cache);
    let mut coverage = serde_json::to_value(tp_index::store::Coverage::default())?;
    if let Some(progress) = &index_progress {
        coverage["index_progress"] = serde_json::to_value(progress)?;
    }
    Ok(budget.render(&serde_json::json!({
        "generation": 0,
        "coverage": coverage,
        "state": "warming",
        "index_progress": index_progress,
        "semantic_feature": cfg!(feature = "semantic"),
        "tokenizer": "o200k_base",
    }))?)
}
