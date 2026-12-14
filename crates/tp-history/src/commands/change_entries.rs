use super::{
    ByteSpan, FileChange, GitOid, History, Result, ResultEntry, Target, comparison,
    ensure_diff_capacity, results, selected, staging, symbol_entries,
};

pub(super) fn entries(
    history: &History,
    before: Option<&GitOid>,
    after: &GitOid,
    changes: &[FileChange],
    target: Option<&Target>,
) -> Result<(Vec<ResultEntry>, usize, bool)> {
    let mut entries = Vec::with_capacity(changes.len().min(results::MAX_HITS));
    let mut excluded = 0;
    let mut staged_bytes = 0usize;
    let selected_count = changes.iter().filter(|c| selected(c, target)).count();
    let mut truncated = selected_count > results::MAX_HITS;
    for (file_index, change) in changes
        .iter()
        .filter(|c| selected(c, target))
        .take(results::MAX_HITS)
        .enumerate()
    {
        let entry = match comparison::entry(history, before, after, change) {
            Ok(entry) => entry,
            Err(error) => {
                excluded += 1;
                let Some(file) = change.after.as_ref().or(change.before.as_ref()) else {
                    continue;
                };
                let status = match file.mode.as_str() {
                    "120000" => "symlink_excluded",
                    "160000" => "gitlink_excluded",
                    _ if error.is_resource_limited() => "resource_excluded",
                    _ => "object_unavailable",
                };
                let excluded_entry =
                    ResultEntry::Change(Box::new(tp_index::results::ChangeEntry {
                        handle: String::new(),
                        name: file.path.clone(),
                        status: status.into(),
                        before: None,
                        after: None,
                        correspondence: "unavailable".into(),
                    }));
                let charge = staging::entry_charge(&excluded_entry)?;
                if charge > staging::ENTRY_BYTES.saturating_sub(staged_bytes) {
                    truncated = true;
                    break;
                }
                staged_bytes += charge;
                entries.push(excluded_entry);
                continue;
            }
        };
        let entry_bytes = staging::entry_charge(&ResultEntry::Change(Box::new(entry.clone())))?;
        let remaining = staging::ENTRY_BYTES.saturating_sub(staged_bytes) / entry_bytes.max(1);
        if remaining == 0 {
            truncated = true;
            excluded += 1;
            break;
        }
        let previous_count = entries.len();
        if let Some(target) = target.filter(|t| t.symbol.is_some()) {
            entries.extend(symbol_entries(history, entry, target)?);
        } else if target.is_some()
            && let (Some(before_side), Some(after_side)) =
                (entry.before.as_ref(), entry.after.as_ref())
            && change.status != "renamed_exact_blob"
        {
            let old = history.repository.blob(&before_side.blob)?;
            let new = history.repository.blob(&after_side.blob)?;
            ensure_diff_capacity(&old, &new)?;
            let changes = tp_runtime::line_diff::diff_sources(&old, &new);
            truncated |= changes.changes.len()
                > results::MAX_HITS
                    .saturating_sub(entries.len())
                    .min(remaining);
            for change in changes.changes.into_iter().take(
                results::MAX_HITS
                    .saturating_sub(entries.len())
                    .min(remaining),
            ) {
                let mut hunk = entry.clone();
                if let Some(preimage) = hunk.before.as_mut() {
                    preimage.span = context_span(&old, change.before);
                }
                if let Some(postimage) = hunk.after.as_mut() {
                    postimage.span = context_span(&new, change.after);
                }
                entries.push(ResultEntry::Change(Box::new(hunk)));
            }
        } else {
            entries.push(ResultEntry::Change(Box::new(entry)));
        }
        staged_bytes += entry_bytes * (entries.len() - previous_count);
        if entries.len() >= results::MAX_HITS {
            truncated |= file_index + 1 < selected_count;
            break;
        }
    }
    Ok((entries, excluded, truncated))
}

fn context_span(bytes: &[u8], span: ByteSpan) -> ByteSpan {
    let previous = bytes[..span.start_usize()]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |p| p + 1);
    let start = if previous == 0 {
        0
    } else {
        bytes[..previous - 1]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |p| p + 1)
    };
    let end = bytes[span.end_usize()..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |p| span.end_usize() + p + 1);
    ByteSpan {
        start: u32::try_from(start).unwrap_or(u32::MAX),
        end: u32::try_from(end).unwrap_or(u32::MAX),
    }
}
