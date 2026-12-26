//! Standalone linked-worktree read routing and immutable parent-result ownership.
use super::Arguments;
use crate::cli_errors::{CodedContext, ErrorCodeExt};
use anyhow::{Result, bail, ensure};
use std::{os::unix::fs::MetadataExt, path::Path};
use tp_index::{
    results, search, source,
    store::{Store, is_index_cache_unavailable, is_index_cannot_open, is_index_warming},
};
use tp_kernel::coded_error::{CodeDetail, CodedFailure, ErrorCode};
use tp_runtime::{output::OutputBudget, query_deadline::QueryDeadline};

#[expect(
    clippy::too_many_arguments,
    reason = "internal read helper threads borrowed store, fallback, session, and budget"
)]
#[expect(
    clippy::too_many_lines,
    reason = "single read-verb dispatch with worktree fallback and diagnostics"
)]
pub(super) fn retrieve_read(
    root: &Path,
    cache: &Path,
    store: &Store,
    mut fallback: Option<crate::workspace::ParentFallback>,
    verb: &str,
    options: &Arguments,
    session: &mut tp_index::semantic_runtime::SemanticSession,
    context: &tp_kernel::request_context::RequestContext,
    log_queue: Option<&crate::diagnostics::DiagnosticQueue>,
    preparation_manager: Option<&super::super::semantic_commands::PreparationHandle>,
    budget: &OutputBudget,
    deadline: &QueryDeadline,
) -> Result<String> {
    let parent_identity = fallback
        .as_ref()
        .map(|fallback| crate::workspace::ParentIndexIdentity::capture(store, fallback))
        .transpose()?;
    let words = &options.words[1..];
    let request_words = &options.words;
    let text = words.join(" ");
    let query = if verb == "search" && !text.starts_with("refs:") {
        Some(search::Query::parse(&text)?)
    } else {
        None
    };
    let mut map_miss = None;
    let mut trace = if options.diagnostics == "off" {
        search::telemetry::RetrievalTrace::disabled()
    } else {
        search::telemetry::RetrievalTrace::default()
    };
    // A parent-index search reranks after its worktree recheck, so its
    // diagnostics event waits for that stage.
    let mut parent_search_trace = None;
    let mut set = match verb {
        "refs" => search::references(store, &search::reference_query(&text)?)?,
        "map" => {
            let found = search::map(store, words.first().map_or("", String::as_str))?;
            map_miss = search::map_miss(&found);
            found
        }
        "search" if text.starts_with("refs:") => {
            search::references(store, &search::reference_query(&text)?)?
        }
        "search" => {
            let Some(query) = query.as_ref() else {
                bail!(coded!(Usage, "search requires a query"));
            };
            #[cfg(feature = "semantic")]
            let preparation_error = if preparation_manager.is_some()
                && options.sem
                && !options.no_daemon
                && query.semantic_eligible()
            {
                tp_index::semantic_preparation::request_from_search(root, cache).err()
            } else {
                None
            };
            #[cfg(not(feature = "semantic"))]
            let preparation_error: Option<anyhow::Error> = {
                let _ = preparation_manager;
                None
            };
            let mut result = search::search_with_session(
                store,
                query,
                search::SearchSession {
                    lanes: search::RetrievalLanes::from_flags(
                        options.sem,
                        options.rerank && fallback.is_none(),
                    ),
                    cache: store.index_cache(),
                    session,
                    trace: &mut trace,
                    deadline,
                },
            );
            if let (Some(error), Ok(set)) = (preparation_error, &mut result) {
                set.coverage["semantic_preparation_error"] =
                    tp_kernel::short_text::lane_reason(&error.to_string()).into();
            }
            if fallback.is_some() && result.is_ok() {
                parent_search_trace = Some(trace);
            } else {
                record_search_event(options, context, log_queue, cache, trace, result.is_ok());
            }
            result?
        }
        _ => unreachable!(),
    };
    if let Some(mut fallback) = fallback.take() {
        let origin = search::InvocationDirectory::within(store.root.as_path(), root);
        let empty_query = search::Query::default();
        let request_query = query.as_ref().unwrap_or(&empty_query);
        let mut hashes = crate::workspace::WorktreeHashes::default();
        let rerank = parent_search_trace
            .as_mut()
            .filter(|_| options.rerank && request_query.semantic_eligible())
            .map(|trace| crate::workspace::ParentRerank {
                scorer: &*session,
                trace,
            });
        let changed = fallback.complete_answer(
            store,
            &(verb, request_words, request_query, &origin),
            &mut set,
            &mut hashes,
            rerank,
            deadline,
        );
        if let Some(trace) = parent_search_trace {
            record_search_event(options, context, log_queue, cache, trace, changed.is_ok());
        }
        let changed = changed?;
        let differing = fallback.check_hits(&store.root, &set.hits, &mut hashes, changed);
        let differing_hits = set.hits.iter().filter(|hit| differing.flags(hit)).count();
        for hit in &mut set.hits {
            hit.differs |= differing.flags(hit);
        }
        fallback.describe(&mut set.coverage, &differing, differing_hits);
        let Some(identity) = parent_identity else {
            bail!(coded!(
                StaleResult,
                "parent-index identity is missing; search again"
            ));
        };
        identity.validate_publication(store)?;
        ensure!(
            set.generation == identity.generation,
            coded!(
                StaleResult,
                "parent index changed during retrieval; search again"
            )
        );
        set.coverage["parent_index"] = serde_json::to_value(identity)?;
    } else if verb == "map"
        && let Some(path) = request_words.get(1)
    {
        crate::workspace::ParentFallback::refresh_current_map(store, path, &mut set)?;
    }
    if verb == "map"
        && let Some(miss) = search::map_miss(&set)
    {
        bail!(map_miss.unwrap_or(miss));
    }
    let incomplete_miss = verb == "search"
        && set.hits.is_empty()
        && (set.truncated || crate::cli::search_recovery::partial_coverage(&set.coverage));
    if incomplete_miss {
        set.coverage["absence"] = "not_proven".into();
        if let Some(coverage) = set.coverage.as_object_mut() {
            coverage.remove("filter_diagnosis");
        }
    }
    let id = results::save(store, set)
        .map_err(|error| tp_index::store::index_cache_unavailable(store.results_cache(), error))?;
    let page = results::page(store, &id, 0, options.limit, budget)?;
    if incomplete_miss {
        crate::cli::search_recovery::RetryScope::Original.suggest(options, budget, page)
    } else {
        Ok(page)
    }
}

/// Records a search's server diagnostics event with its retrieval trace.
fn record_search_event(
    options: &Arguments,
    context: &tp_kernel::request_context::RequestContext,
    log_queue: Option<&crate::diagnostics::DiagnosticQueue>,
    cache: &Path,
    trace: search::telemetry::RetrievalTrace,
    succeeded: bool,
) {
    if options.diagnostics == "off" {
        return;
    }
    let mut event = crate::diagnostics::RequestEvent::new(
        context.clone(),
        crate::diagnostics::Operation::Search,
        if succeeded {
            crate::diagnostics::Outcome::Success
        } else {
            crate::diagnostics::Outcome::Failure
        },
    );
    event.stage = crate::diagnostics::EventStage::Server;
    event.retrieval = Some(trace);
    if let Some(queue) = log_queue {
        queue.record(event);
    } else {
        crate::diagnostics::best_effort_record(
            cache,
            crate::cli::emission::diagnostics_mode(options),
            event,
        );
    }
}

pub(super) fn show_read(
    root: &Path,
    cache: &Path,
    store: Store,
    fallback: Option<crate::workspace::ParentFallback>,
    options: &Arguments,
    budget: &OutputBudget,
    deadline: &QueryDeadline,
) -> Result<String> {
    let target = source::acquisition::show_target(&options.words)
        .with_coded_context(|| coded!(Usage, "command requires an explicit argument"))?;
    let side = options
        .side
        .as_deref()
        .map(source::SourceSide::parse)
        .transpose()?;
    let origin = search::InvocationDirectory::within(store.root.as_path(), root);
    if let Some(fallback) = fallback.filter(|_| target.starts_with("sym:")) {
        let mut view = crate::workspace::ParentIndexView { store, fallback };
        let identity = crate::workspace::ParentIndexIdentity::capture(&view.store, &view.fallback)?;
        let (mut source, read) =
            crate::workspace::acquire_through_parent(&mut view, &target, side, &origin, deadline)?;
        source.handle = save_parent_identity(&view.store, &source.handle, &identity)?;
        let mut metadata = serde_json::json!({"served_from":identity.served_from.clone()});
        if let Some(read) = read {
            read.annotate(
                identity
                    .served_from
                    .strip_suffix(" index")
                    .unwrap_or(&identity.served_from),
                &mut metadata,
            );
        }
        return Ok(source::render_owned(source, budget, &metadata)?);
    }
    if let Some(handle) = target_handle(&target) {
        let saved_parent = parent_result_store(root, cache, &store, &handle, deadline)?;
        let read_store = saved_parent.as_ref().map_or(&store, |(parent, _)| parent);
        let identity = saved_parent.as_ref().map(|(_, identity)| identity);
        if identity.is_none() {
            let generation = stored_generation(&store, &handle)?;
            ensure!(
                generation == 0 || store.index_root() == store.root,
                coded!(StaleResult, "parent-index origin is missing; search again")
            );
        }
        let acquired = match source::acquisition::acquire(read_store, &target, side, &origin) {
            Err(error)
                if let Some(identity) = identity
                    && ErrorCode::StaleSource.matches(&error) =>
            {
                let (generation, entry) = results::entry(read_store, &handle)?;
                let _ = generation;
                let (mut current, read) =
                    crate::workspace::reextracted_entry(read_store, &handle, &entry)?
                        .ok_or(error)?;
                if let Some(offset) = target_offset(&target)? {
                    ensure!(
                        offset >= current.span.start_usize() && offset <= current.span.end_usize(),
                        coded!(InvalidCursor, "offset outside original source range")
                    );
                    current.span =
                        tp_kernel::identity::ByteSpan::new(offset, current.span.end_usize())?;
                }
                let mut metadata = serde_json::json!({
                    "served_from": identity.served_from,
                });
                read.annotate(
                    identity
                        .served_from
                        .strip_suffix(" index")
                        .unwrap_or("parent"),
                    &mut metadata,
                );
                return Ok(source::render_owned(current, budget, &metadata)?);
            }
            Err(error)
                if identity.is_some()
                    && error.error_detail() == Some(CodeDetail::PathMissingOrUnsafe) =>
            {
                if let Some(missing) = error.coded_error() {
                    bail!(
                        missing.appended("; path absent in this worktree; present in parent index")
                    );
                }
                return Err(error.into());
            }
            acquired => acquired?,
        };
        let mut metadata = serde_json::json!({});
        if let Some(identity) = identity {
            metadata["served_from"] = identity.served_from.clone().into();
        }
        return Ok(source::render_owned(acquired, budget, &metadata)?);
    }
    Ok(source::show_with_side(&store, &target, side, budget)?)
}

pub(super) fn context_read(
    root: &Path,
    cache: &Path,
    store: &Store,
    handle: &str,
    deadline: &QueryDeadline,
    budget: &OutputBudget,
) -> Result<String> {
    ensure!(
        !handle.starts_with("read:"),
        coded!(InvalidHandle, "context requires a live result handle")
    );
    let handle = target_handle(handle)
        .with_coded_context(|| coded!(InvalidHandle, "context requires a live result handle"))?;
    ensure!(
        stored_generation(store, &handle)? > 0,
        coded!(
            StaleResult,
            "current-path handles have no indexed context; search again"
        )
    );
    match parent_result_store(root, cache, store, &handle, deadline)? {
        Some((parent, _identity)) => Ok(search::context(&parent, &handle, budget)?),
        None => {
            ensure!(
                store.index_root() == store.root,
                coded!(StaleResult, "parent-index origin is missing; search again")
            );
            Ok(search::context(store, &handle, budget)?)
        }
    }
}

fn parent_result_store(
    root: &Path,
    cache: &Path,
    store: &Store,
    handle: &str,
    deadline: &QueryDeadline,
) -> Result<Option<(Store, crate::workspace::ParentIndexIdentity)>> {
    parent_result_store_for_set(root, cache, store, &result_set_id(handle)?, deadline)
}

fn result_set_id(handle: &str) -> Result<String> {
    let parsed: tp_kernel::identity::ResultHandle = handle.parse()?;
    Ok(parsed.set.to_string())
}

fn stored_generation(store: &Store, handle: &str) -> Result<i64> {
    Ok(results::load_entries(store, &result_set_id(handle)?)?.generation)
}

fn parent_result_store_for_set(
    root: &Path,
    cache: &Path,
    store: &Store,
    set_id: &str,
    deadline: &QueryDeadline,
) -> Result<Option<(Store, crate::workspace::ParentIndexIdentity)>> {
    let set = results::load_entries(store, set_id)?;
    let Some(value) = set.coverage.get("parent_index").cloned() else {
        return Ok(None);
    };
    let identity: crate::workspace::ParentIndexIdentity = serde_json::from_value(value)
        .with_coded_context(|| {
            coded!(
                StaleResult,
                "parent-index identity is invalid; search again"
            )
        })?;
    let member = validate_parent_worktree(
        root,
        &identity,
        deadline.cap(crate::workspace::member_root::GIT_PROBE_TIMEOUT),
    )?;
    let parent_root = member.member.root;
    let parent_cache = crate::cli::cache_path(&parent_root, None)?;
    let parent =
        Store::open_read(&parent_root, &parent_cache, deadline.clone()).map_err(|error| {
            let error = super::classify_query_error(deadline, error.into());
            if tp_kernel::coded_error::ErrorCode::TimedOut.is_code_of(&error) {
                error
            } else {
                anyhow::anyhow!(coded!(
                    StaleResult,
                    "saved parent index is no longer available; search again"
                ))
                .context(error)
            }
        })?;
    identity.validate_publication(&parent)?;
    Ok(Some((parent.reading_from(root, cache)?, identity)))
}

fn validate_parent_worktree(
    root: &Path,
    identity: &crate::workspace::ParentIndexIdentity,
    timeout: std::time::Duration,
) -> Result<crate::workspace::member_root::MemberRoot> {
    let member = crate::workspace::member_root::standalone_worktree(root, timeout)
        .with_coded_context(|| {
            coded!(
                StaleResult,
                "linked worktree identity changed; search again"
            )
        })?;
    let worktree_metadata = member.root.metadata().with_coded_context(|| {
        coded!(StaleResult, "linked worktree is unavailable; search again")
    })?;
    ensure!(
        tp_kernel::path_codec::encode_path(&member.root) == identity.worktree_root
            && worktree_metadata.dev() == identity.worktree_device
            && worktree_metadata.ino() == identity.worktree_inode,
        coded!(StaleResult, "linked worktree was replaced; search again")
    );
    let parent_root = tp_kernel::path_codec::decode_path(&identity.root)?
        .canonicalize()
        .with_coded_context(|| {
            coded!(StaleResult, "parent checkout is unavailable; search again")
        })?;
    ensure!(
        parent_root == member.member.root,
        coded!(
            StaleResult,
            "saved parent index belongs to another checkout; search again"
        )
    );
    Ok(member)
}

pub(super) fn more_read(
    store: &Store,
    cursor: &str,
    limit: usize,
    budget: &OutputBudget,
) -> Result<String> {
    let cursor: tp_kernel::identity::ResultCursor = cursor.parse()?;
    let set_id = cursor.set.to_string();
    let set = results::load_entries(store, &set_id)?;
    if let Some(value) = set.coverage.get("parent_index") {
        let identity: crate::workspace::ParentIndexIdentity = serde_json::from_value(value.clone())
            .with_coded_context(|| {
                coded!(
                    StaleResult,
                    "parent-index identity is invalid; search again"
                )
            })?;
        // Page snapshots survive parent republishes, but their worktree cache
        // belongs to the checkout that created the result set.
        validate_parent_worktree(
            &store.root,
            &identity,
            crate::workspace::member_root::GIT_PROBE_TIMEOUT,
        )?;
    }
    Ok(results::more(store, &cursor.to_string(), limit, budget)?)
}

fn save_parent_identity(
    store: &Store,
    handle: &str,
    identity: &crate::workspace::ParentIndexIdentity,
) -> Result<String> {
    let parsed: tp_kernel::identity::ResultHandle = handle.parse()?;
    let mut set = results::load_entries(store, &parsed.set.to_string())?;
    identity.validate_publication(store)?;
    ensure!(
        set.generation == identity.generation,
        coded!(
            StaleResult,
            "parent index changed during retrieval; search again"
        )
    );
    set.coverage["parent_index"] = serde_json::to_value(identity)?;
    let new_set =
        results::save_entries(store, set.generation, set.coverage, set.hits, set.truncated)
            .map_err(|error| {
                tp_index::store::index_cache_unavailable(store.results_cache(), error)
            })?;
    Ok(format!("{new_set}:{}", parsed.ordinal))
}

fn target_offset(target: &str) -> Result<Option<usize>> {
    let Some(cursor) = target.strip_prefix("read:") else {
        return Ok(None);
    };
    let (_, offset) = cursor
        .rsplit_once('@')
        .with_coded_context(|| coded!(InvalidCursor, "expected read:HANDLE@BYTE_OFFSET"))?;
    Ok(Some(offset.parse().with_coded_context(|| {
        coded!(InvalidCursor, "invalid byte offset")
    })?))
}

/// New parent-index reads cover search, refs, map, and symbol lookup.
pub(super) fn can_use_parent(options: &Arguments, error: &tp_index::IndexError) -> bool {
    if !(is_index_warming(error)
        || is_index_cache_unavailable(error)
        || is_index_cannot_open(error))
    {
        return false;
    }
    match options.words.first().map(String::as_str) {
        Some("search" | "refs" | "map") => true,
        Some("show") => source::acquisition::show_target(&options.words)
            .is_some_and(|target| target.starts_with("sym:")),
        _ => false,
    }
}

pub(super) fn can_read_without_index(options: &Arguments) -> bool {
    match options.words.first().map(String::as_str) {
        Some("more" | "ctx") => true,
        Some("show") => source::acquisition::show_target(&options.words)
            .is_some_and(|target| !target.starts_with("sym:")),
        _ => false,
    }
}

fn target_handle(target: &str) -> Option<String> {
    let target = target.strip_prefix("read:").unwrap_or(target);
    let target = target.rsplit_once('@').map_or(target, |(handle, _)| handle);
    let target = match target.rsplit_once(':') {
        Some((handle, side @ ("before" | "after"))) => {
            let _ = side;
            handle
        }
        _ => target,
    };
    target
        .parse::<tp_kernel::identity::ResultHandle>()
        .ok()
        .map(|handle| handle.to_string())
}
