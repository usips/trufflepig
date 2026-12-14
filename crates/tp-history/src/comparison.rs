use super::staging::{self, StagingBudget};
use super::{GitOid, History, Path, Result, history_error::HistoryContext, storage};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::os::unix::ffi::OsStrExt;
use tp_index::results::{ChangeEntry, HistoricalSource};
use tp_kernel::coded_error::CodedContext;
use tp_kernel::identity::ByteSpan;
mod retained_changes;
use retained_changes::{compare_trees, decode_changes};
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct TreeFile {
    pub path: String,
    pub oid: GitOid,
    pub mode: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct FileChange {
    pub before: Option<TreeFile>,
    pub after: Option<TreeFile>,
    pub status: String,
}

pub(super) fn tree(
    history: &History,
    revision: Option<&GitOid>,
) -> Result<BTreeMap<String, TreeFile>> {
    Ok(tree_unscoped(history, revision)?
        .into_values()
        .filter_map(|file| scope_file(history, file))
        .map(|file| (file.path.clone(), file))
        .collect())
}

fn scope_file(history: &History, mut file: TreeFile) -> Option<TreeFile> {
    let prefix = tp_kernel::path_codec::encode_path(Path::new(&history.repository.root_prefix));
    file.path = file.path.strip_prefix(&prefix)?.to_owned();
    Some(file)
}

fn tree_unscoped(
    history: &History,
    revision: Option<&GitOid>,
) -> Result<BTreeMap<String, TreeFile>> {
    let Some(revision) = revision else {
        return Ok(BTreeMap::new());
    };
    let rev_hex = revision.to_hex();
    let data =
        history
            .repository
            .run(&["ls-tree", "-rz", "--full-tree", rev_hex.as_str(), "--"])?;
    parse_tree(&data)
}

fn parse_tree(data: &[u8]) -> Result<BTreeMap<String, TreeFile>> {
    let mut budget = StagingBudget::new(staging::TREE_BYTES);
    budget.reserve(4096)?;
    let mut entries = BTreeMap::new();
    for row in data.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let split = row
            .iter()
            .position(|&b| b == b'\t')
            .with_coded_context(|| coded!(HistoryUnavailable, "malformed tree record"))?;
        let fields = std::str::from_utf8(&row[..split])?
            .split_whitespace()
            .collect::<Vec<_>>();
        if fields.len() != 3 {
            return Err(coded!(HistoryUnavailable, "malformed tree entry").into());
        }
        let raw = &row[split + 1..];
        if raw.len() > staging::PATH_BYTES / 3 {
            return Err(coded!(HistoryResourceLimited, "historical path staging limit").into());
        }
        let path = tp_kernel::path_codec::encode_path(Path::new(std::ffi::OsStr::from_bytes(raw)));
        budget.reserve(
            path.capacity()
                + path.len()
                + std::mem::size_of::<TreeFile>()
                + std::mem::size_of::<String>()
                + 256,
        )?;
        entries.insert(
            path.clone(),
            TreeFile {
                path,
                oid: GitOid::parse(fields[2])?,
                mode: fields[0].into(),
            },
        );
    }
    Ok(entries)
}

pub(super) fn compare(
    history: &History,
    before: Option<&GitOid>,
    after: &GitOid,
) -> Result<Vec<FileChange>> {
    let before_hex = before.map(GitOid::to_hex);
    let before_key = before_hex.as_deref().unwrap_or("");
    let after_hex = after.to_hex();
    // Cached facts are repository-wide only for full roots; subtree membership stays local.
    if history.repository.root_prefix.is_empty() {
        use rusqlite::OptionalExtension;
        let cached: Option<String> = history
            .conn
            .query_row(
                "SELECT CASE WHEN length(CAST(payload AS BLOB))<=8388608 THEN payload ELSE NULL END FROM changes WHERE before_oid=?1 AND after_oid=?2",
                rusqlite::params![before_key, after_hex.as_str()],
                |r| r.get::<_,Option<String>>(0),
            )
            .optional()?.flatten();
        if let Some(payload) = cached {
            return decode_changes(&payload);
        }
    }
    let mut changes = compare_trees(
        tree_unscoped(history, before)?,
        tree_unscoped(history, Some(after))?,
    )?;
    if history.repository.root_prefix.is_empty() {
        let payload = staging::bounded_json(&changes, staging::CACHE_BYTES);
        let _writer = storage::write_lease(&history.cache)?;
        if let Ok(payload) = payload
            && storage::capacity(history).is_ok()
        {
            history.conn.execute(
                "INSERT OR IGNORE INTO changes VALUES(?1,?2,?3)",
                rusqlite::params![before_key, after_hex.as_str(), payload],
            )?;
        }
    }
    if !history.repository.root_prefix.is_empty() {
        changes = changes
            .into_iter()
            .filter_map(|change| {
                let before = change.before.and_then(|f| scope_file(history, f));
                let after = change.after.and_then(|f| scope_file(history, f));
                if before.is_none() && after.is_none() {
                    return None;
                }
                let status = if change.status == "renamed_exact_blob"
                    && (before.is_none() || after.is_none())
                {
                    if before.is_none() {
                        "scope_boundary_added".into()
                    } else {
                        "scope_boundary_deleted".into()
                    }
                } else {
                    change.status
                };
                Some(FileChange {
                    before,
                    after,
                    status,
                })
            })
            .collect();
    }
    Ok(changes)
}

pub(super) fn source(
    history: &History,
    revision: &GitOid,
    file: &TreeFile,
) -> Result<HistoricalSource> {
    if !matches!(file.mode.as_str(), "100644" | "100755") {
        return Err(coded!(HistorySourceExcluded, "symlink or gitlink").into());
    }
    let bytes = history.repository.blob(&file.oid)?;
    Ok(HistoricalSource {
        repository: tp_kernel::path_codec::encode_path(&history.repository.common_dir),
        commit: revision.clone(),
        blob: file.oid.clone(),
        revision: tp_kernel::identity::ContentRevision::of(&bytes),
        path: file.path.clone(),
        span: ByteSpan::new(0, bytes.len())?,
    })
}

pub(super) fn entry(
    history: &History,
    before: Option<&GitOid>,
    after: &GitOid,
    change: &FileChange,
) -> Result<ChangeEntry> {
    let old = change
        .before
        .as_ref()
        .zip(before)
        .map(|(f, r)| source(history, r, f))
        .transpose()?;
    let new = change
        .after
        .as_ref()
        .map(|f| source(history, after, f))
        .transpose()?;
    Ok(ChangeEntry {
        handle: String::new(),
        name: change
            .after
            .as_ref()
            .or(change.before.as_ref())
            .context("empty change")?
            .path
            .clone(),
        status: change.status.clone(),
        before: old,
        after: new,
        correspondence: if change.status == "renamed_exact_blob" {
            "unique_exact_blob"
        } else {
            "path"
        }
        .into(),
    })
}
