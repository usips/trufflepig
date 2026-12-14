//! Net comparisons read per-file original bytes from one published live generation.

use super::staging::{ENTRY_BYTES, TREE_BYTES};
use super::{History, Result, comparison, source_diff, targets::Target};
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeMap;
use tp_index::{
    results::{self, ChangeEntry, ResultEntry},
    store::Store,
};
use tp_kernel::{
    identity::{ByteSpan, GitOid},
    path_codec::encode_path,
};
use tp_runtime::output::OutputBudget;

const MAX_PATH_VECTOR_BYTES: usize = 1024 * 1024;
const MAX_DIFF_LINES: usize = 100_000;

#[cfg(test)]
mod tests;
mod uncommitted_diff;

pub(super) fn since_uncommitted(
    history: &History,
    store: &mut Store,
    revision: &GitOid,
    target: Option<&str>,
    budget: &OutputBudget,
) -> Result<String> {
    store.index()?;
    let target = match super::commands::select(store, target, budget)? {
        Ok(target) => target,
        Err(response) => return Ok(response),
    };
    let old_tree = comparison::tree(history, Some(revision))?;
    let (entries, publication, excluded, truncated) =
        store.with_publication(|conn, publication| {
            let files = load_published_files(conn)?;
            let paths = merged_paths(&old_tree, &files)?;
            let repository = encode_path(&history.repository.common_dir);
            let mut state = uncommitted_diff::UncommittedDiffState {
                history,
                conn,
                revision,
                publication,
                repository: &repository,
                target: target.as_ref(),
                entries: Vec::with_capacity(paths.len().min(128)),
                entry_bytes: 0,
                excluded: 0,
                truncated: false,
            };
            for path in paths {
                if target.as_ref().is_some_and(|target| target.path != *path) {
                    continue;
                }
                if state.entries.len() >= results::MAX_HITS {
                    state.truncated = true;
                    break;
                }
                state.inspect_path(path, old_tree.get(path), files.get(path))?;
            }
            Ok::<_, crate::HistoryError>((
                state.entries,
                publication.clone(),
                state.excluded,
                state.truncated,
            ))
        })?;
    let id = results::save_entries(
        store,
        publication.generation,
        json!({
            "operation":"since", "before":revision, "captured_head":history.tip,
            "endpoint":"published_working_tree", "publication":publication,
            "comparison":"direct_net", "excluded":excluded,
            "source":"explicit_show_required", "absent_paths":"deletion_requires_published_observation",
        }),
        entries,
        truncated,
    )?;
    Ok(results::page(store, &id, 0, 20, budget)?)
}

type ChangedSpans = (Option<ByteSpan>, Option<ByteSpan>, String);

fn retain_entry(
    entries: &mut Vec<ResultEntry>,
    staged: &mut usize,
    cost: usize,
    entry: ResultEntry,
) -> Result<()> {
    if cost > ENTRY_BYTES.saturating_sub(*staged) {
        return Err(coded!(
            HistoryResourceLimited,
            "result entries exceed staging limit"
        )
        .into());
    }
    *staged += cost;
    entries.push(entry);
    Ok(())
}

fn changed_spans(
    path: &str,
    old: Option<&[u8]>,
    new: Option<&[u8]>,
    target: Option<&Target>,
) -> Result<(Vec<ChangedSpans>, bool)> {
    let differences =
        tp_runtime::line_diff::diff_sources(old.unwrap_or_default(), new.unwrap_or_default());
    if let Some(target) = target.filter(|target| target.symbol.is_some()) {
        let before = tp_extract::extract(path, old.unwrap_or_default());
        let after = tp_extract::extract(path, new.unwrap_or_default());
        let correspondence = source_diff::correspond_declarations(
            old.unwrap_or_default(),
            new.unwrap_or_default(),
            &before,
            &after,
            &differences,
        );
        let mut selected = Vec::with_capacity(correspondence.len().min(16));
        let mut truncated = false;
        for relation in correspondence {
            if relation.relation == source_diff::DeclarationRelation::Unchanged {
                continue;
            }
            let left = relation.before.map(|index| &before.definitions[index]);
            let right = relation.after.map(|index| &after.definitions[index]);
            if !left
                .into_iter()
                .chain(right)
                .any(|definition| Some(definition.name.as_ref()) == target.symbol.as_deref())
            {
                continue;
            }
            // A selected occurrence remains distinct when its name has duplicates.
            if target.span.is_some_and(|span| {
                !left
                    .into_iter()
                    .chain(right)
                    .any(|definition| definition.start == span.start && definition.end == span.end)
            }) {
                continue;
            }
            let before = left
                .map(|definition| ByteSpan::new(definition.start_usize(), definition.end_usize()))
                .transpose()?;
            let after = right
                .map(|definition| ByteSpan::new(definition.start_usize(), definition.end_usize()))
                .transpose()?;
            if selected.len() == results::MAX_HITS {
                truncated = true;
                break;
            }
            selected.push((
                before,
                after,
                serde_json::to_value(relation.relation)?
                    .as_str()
                    .unwrap_or("uncertain")
                    .into(),
            ));
        }
        return Ok((selected, truncated));
    }
    if differences.changes.is_empty() {
        return Ok((
            vec![(
                old.map(|bytes| ByteSpan::new(0, bytes.len())).transpose()?,
                new.map(|bytes| ByteSpan::new(0, bytes.len())).transpose()?,
                "path".into(),
            )],
            false,
        ));
    }
    let truncated = differences.changes.len() > results::MAX_HITS;
    Ok((
        differences
            .changes
            .into_iter()
            .take(results::MAX_HITS)
            .map(|change| {
                (
                    old.map(|_| change.before),
                    new.map(|_| change.after),
                    "path".into(),
                )
            })
            .collect(),
        truncated,
    ))
}

fn line_number(bytes: &[u8], offset: usize) -> usize {
    bytes[..offset]
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count()
        + 1
}

fn unavailable(path: &str, status: &str) -> ResultEntry {
    ResultEntry::Change(Box::new(ChangeEntry {
        handle: String::new(),
        name: path.into(),
        status: status.into(),
        before: None,
        after: None,
        correspondence: "unavailable".into(),
    }))
}

type PublishedFiles = BTreeMap<String, (Option<String>, String)>;

fn load_published_files(conn: &Connection) -> Result<PublishedFiles> {
    let metadata_estimate: i64 = conn.query_row(
        "SELECT coalesce(sum(length(CAST(path AS BLOB))+coalesce(length(CAST(revision AS BLOB)),0)+length(CAST(status AS BLOB))+256),0) FROM files",
        [],
        |row| row.get(0),
    )?;
    if !(metadata_estimate >= 0 && metadata_estimate <= TREE_BYTES as i64) {
        return Err(coded!(
            HistoryResourceLimited,
            "working tree metadata exceeds staging limit"
        )
        .into());
    }
    let mut metadata_bytes = 0;
    let mut files = BTreeMap::new();
    let mut query = conn.prepare("SELECT path,revision,status FROM files ORDER BY path")?;
    for row in query.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            (row.get::<_, Option<String>>(1)?, row.get::<_, String>(2)?),
        ))
    })? {
        let (path, file) = row?;
        metadata_bytes +=
            path.capacity() + file.0.as_ref().map_or(0, String::capacity) + file.1.capacity() + 256;
        if metadata_bytes > TREE_BYTES {
            return Err(coded!(
                HistoryResourceLimited,
                "working tree metadata exceeds staging limit"
            )
            .into());
        }
        files.insert(path, file);
    }
    Ok(files)
}

fn merged_paths<'a>(
    old_tree: &'a BTreeMap<String, comparison::TreeFile>,
    files: &'a PublishedFiles,
) -> Result<Vec<&'a String>> {
    let path_count = old_tree
        .len()
        .checked_add(files.len())
        .ok_or_else(|| coded!(HistoryResourceLimited, "path count overflow"))?;
    if path_count > MAX_PATH_VECTOR_BYTES / std::mem::size_of::<&String>() {
        return Err(coded!(
            HistoryResourceLimited,
            "path references exceed staging limit"
        )
        .into());
    }
    let mut paths = Vec::with_capacity(path_count);
    paths.extend(old_tree.keys().chain(files.keys()));
    paths.sort_unstable();
    paths.dedup();
    Ok(paths)
}
