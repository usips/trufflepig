mod change_entries;
use change_entries::entries;
use tp_kernel::coded_error::CodedContext;
mod historical_render;
mod historical_symbols;
use historical_symbols::{symbol_correspondence, symbol_entries};

use super::{
    GitOid, History, OutputBudget, Result, Store, Value,
    comparison::{self, FileChange},
    history_error::HistoryContext,
    source_diff, staging, storage,
    targets::{self, Selection, Target},
    working_tree,
};
use serde_json::json;
use tp_index::results::{self, ResultEntry};
use tp_kernel::identity::ByteSpan;

/// Commits one `hist` request compares.
const MAX_EXAMINED: usize = 256;

pub(super) fn select(
    store: &mut Store,
    target: Option<&str>,
    budget: &OutputBudget,
) -> Result<std::result::Result<Option<Target>, String>> {
    match target.map(|t| targets::resolve(store, t)).transpose()? {
        Some(Selection::Candidates(hits)) => {
            let id = results::save_entries(
                store,
                store.generation()?,
                json!({"outcome":"ambiguous_symbol","selection_required":true}),
                hits.into_iter().map(ResultEntry::LiveSource).collect(),
                false,
            )?;
            Ok(Err(results::page(store, &id, 0, 20, budget)?))
        }
        Some(Selection::Target(target)) => Ok(Ok(Some(*target))),
        None => Ok(Ok(None)),
    }
}

pub(super) fn selected(change: &FileChange, target: Option<&Target>) -> bool {
    target.is_none_or(|t| {
        change.before.as_ref().is_some_and(|f| f.path == t.path)
            || change.after.as_ref().is_some_and(|f| f.path == t.path)
    })
}

pub(super) fn since(
    history: &History,
    store: &mut Store,
    revision: &str,
    target: Option<&str>,
    uncommitted: bool,
    budget: &OutputBudget,
) -> Result<String> {
    let before = history.repository.resolve(revision)?;
    if uncommitted {
        return working_tree::since_uncommitted(history, store, &before, target, budget);
    }
    let target = match select(store, target, budget)? {
        Ok(target) => target,
        Err(response) => return Ok(response),
    };
    let changes = comparison::compare(history, Some(&before), &history.tip)?;
    let (entries, excluded, entry_truncated) = entries(
        history,
        Some(&before),
        &history.tip,
        &changes,
        target.as_ref(),
    )?;
    emit(
        store,
        entries,
        json!({"operation":"since","before":before,"after":history.tip,"endpoint":"captured_head","comparison":"direct_net","excluded":excluded}),
        entry_truncated,
        budget,
    )
}

pub(super) fn diff(
    history: &History,
    store: &mut Store,
    revision: &str,
    target: Option<&str>,
    budget: &OutputBudget,
) -> Result<String> {
    let after = history.repository.resolve(revision)?;
    let before = first_parent(history, &after)?;
    let target = match select(store, target, budget)? {
        Ok(target) => target,
        Err(response) => return Ok(response),
    };
    let changes = comparison::compare(history, before.as_ref(), &after)?;
    let (entries, excluded, entry_truncated) =
        entries(history, before.as_ref(), &after, &changes, target.as_ref())?;
    let response = emit(
        store,
        entries,
        json!({"operation":"diff","before":before,"after":after,"traversal":"first_parent","excluded":excluded,"source":if target.is_some(){"scoped_hunks"}else{"explicit_show_required"}}),
        entry_truncated,
        budget,
    )?;
    if target.is_none() {
        return Ok(response);
    }
    historical_render::scoped_hunks(history, response, budget)
}

fn advance_hist_target(
    history: &History,
    before: Option<&GitOid>,
    after: &GitOid,
    changes: &[FileChange],
    target: &mut Target,
) -> Result<bool> {
    let mut reached_addition = false;
    if target.symbol.is_some() {
        for change in changes {
            if !selected(change, Some(target)) {
                continue;
            }
            let entry = comparison::entry(history, before, after, change)?;
            let (_, span, revision) = symbol_correspondence(history, entry, target)?;
            if let Some(span) = span {
                target.span = Some(span);
                target.revision = revision;
            } else {
                reached_addition = true;
            }
        }
    }
    for change in changes {
        if change.status == "renamed_exact_blob"
            && change.after.as_ref().is_some_and(|f| f.path == target.path)
            && let Some(before_file) = change.before.as_ref()
        {
            target.path = before_file.path.clone();
        }
    }
    Ok(reached_addition)
}

pub(super) fn hist(
    history: &History,
    store: &mut Store,
    target: &str,
    budget: &OutputBudget,
) -> Result<String> {
    let mut target = match select(store, Some(target), budget)? {
        Ok(target) => target.context("missing target")?,
        Err(response) => return Ok(response),
    };
    let tip = history.tip.to_hex();
    let from = target.commit.as_ref().map(GitOid::to_hex);
    // One commit more than is examined tells whether the page is truncated.
    let commits = storage::view_commits(
        &history.conn,
        tip.as_str(),
        from.as_deref(),
        MAX_EXAMINED + 1,
    )?
    .with_coded_context(|| {
        coded!(
            HistoryUnavailable,
            "selected commit is outside captured first-parent view"
        )
    })?;
    let mut collected = Vec::with_capacity(commits.len().min(MAX_EXAMINED));
    let mut excluded = 0usize;
    let mut examined = 0usize;
    let mut scope_boundary = false;
    let mut entry_truncated = false;
    let mut retained_entries = staging::StagingBudget::new(staging::ENTRY_BYTES);
    for commit in commits.iter().take(MAX_EXAMINED) {
        examined += 1;
        let after = GitOid::parse(&commit.oid)?;
        let before = commit.parent.as_deref().map(GitOid::parse).transpose()?;
        let changes = comparison::compare(history, before.as_ref(), &after)?;
        let (mut changes_found, failed, batch_truncated) =
            entries(history, before.as_ref(), &after, &changes, Some(&target))?;
        excluded += failed;
        entry_truncated |= batch_truncated;
        let reached_addition =
            advance_hist_target(history, before.as_ref(), &after, &changes, &mut target)?;
        scope_boundary |= changes
            .iter()
            .any(|c| selected(c, Some(&target)) && c.status.starts_with("scope_boundary"));
        if commit.eligible {
            entry_truncated |=
                changes_found.len() > results::MAX_HITS.saturating_sub(collected.len());
            changes_found.truncate(results::MAX_HITS.saturating_sub(collected.len()));
            for entry in changes_found {
                if retained_entries
                    .reserve(staging::entry_charge(&entry)?)
                    .is_err()
                {
                    entry_truncated = true;
                    break;
                }
                collected.push(entry);
            }
        }
        if reached_addition
            || scope_boundary
            || entry_truncated
            || collected.len() >= results::MAX_HITS
        {
            break;
        }
    }
    let mut coverage = history.status()?;
    coverage["operation"] = json!("hist");
    coverage["examined"] = json!(examined);
    coverage["excluded"] = json!(excluded);
    coverage["scope_boundary"] = json!(scope_boundary);
    emit(
        store,
        collected,
        coverage,
        entry_truncated || examined < commits.len(),
        budget,
    )
}

pub(super) fn first_parent(history: &History, revision: &GitOid) -> Result<Option<GitOid>> {
    let rev_hex = revision.to_hex();
    let output = history
        .repository
        .run(&["cat-file", "commit", rev_hex.as_str()])?;
    for line in output
        .split(|&b| b == b'\n')
        .take_while(|line| !line.is_empty())
    {
        if let Some(parent) = line.strip_prefix(b"parent ") {
            return Ok(Some(GitOid::parse(std::str::from_utf8(parent)?)?));
        }
    }
    Ok(None)
}

fn emit(
    store: &mut Store,
    entries: Vec<ResultEntry>,
    coverage: Value,
    truncated: bool,
    budget: &OutputBudget,
) -> Result<String> {
    let id = results::save_entries(store, store.generation()?, coverage, entries, truncated)?;
    Ok(results::page(store, &id, 0, 20, budget)?)
}

fn ensure_diff_capacity(before: &[u8], after: &[u8]) -> Result<()> {
    if before.iter().filter(|&&b| b == b'\n').count()
        + after.iter().filter(|&&b| b == b'\n').count()
        > 100_000
    {
        return Err(coded!(
            HistoryResourceLimited,
            "diff line-token staging capacity reached"
        )
        .into());
    }
    Ok(())
}
