//! Per-path published-tree loading and entry emission for uncommitted diffs.

use super::{MAX_DIFF_LINES, changed_spans, line_number, retain_entry, unavailable};
use crate::{History, HistoryError, Result, comparison::TreeFile, targets::Target};
use rusqlite::{Connection, OptionalExtension};
use tp_index::{
    results::{self, ChangeEntry, HistoricalSource, Hit, ResultEntry},
    store::{Publication, PublicationChange},
};
use tp_kernel::identity::{ContentRevision, GitOid};

pub(super) struct UncommittedDiffState<'a> {
    pub history: &'a History,
    pub conn: &'a Connection,
    pub revision: &'a GitOid,
    pub publication: &'a Publication,
    pub repository: &'a str,
    pub target: Option<&'a Target>,
    pub entries: Vec<ResultEntry>,
    pub entry_bytes: usize,
    pub excluded: usize,
    pub truncated: bool,
}

impl UncommittedDiffState<'_> {
    pub(super) fn inspect_path(
        &mut self,
        path: &str,
        old_file: Option<&TreeFile>,
        current: Option<&(Option<String>, String)>,
    ) -> Result<()> {
        let entry_cost =
            2 * std::mem::size_of::<ResultEntry>() + 256 + path.len() * 2 + self.repository.len();
        if old_file.is_some_and(|file| !matches!(file.mode.as_str(), "100644" | "100755")) {
            self.excluded += 1;
            return retain_entry(
                &mut self.entries,
                &mut self.entry_bytes,
                entry_cost,
                unavailable(path, "symlink_or_gitlink"),
            );
        }
        let old = match old_file
            .map(|file| self.history.repository.blob(&file.oid))
            .transpose()
        {
            Ok(bytes) => bytes,
            Err(_) => {
                self.excluded += 1;
                return retain_entry(
                    &mut self.entries,
                    &mut self.entry_bytes,
                    entry_cost,
                    unavailable(path, "historical_source_unavailable"),
                );
            }
        };
        let new = read_published_bytes(self.conn, current)?;
        if let Some(expected) = self.target.and_then(|target| target.revision.as_deref())
            && !new
                .as_deref()
                .is_some_and(|bytes| ContentRevision::of(bytes).to_string() == expected)
        {
            return Err(coded!(
                StaleHandle,
                "selected source differs from published revision"
            )
            .into());
        }
        if old.is_none()
            && new.is_none()
            && let Some((_, status)) = current
        {
            self.excluded += 1;
            return retain_entry(
                &mut self.entries,
                &mut self.entry_bytes,
                entry_cost + status.len(),
                unavailable(path, status),
            );
        }
        if old == new {
            return Ok(());
        }
        let lines = old
            .iter()
            .chain(new.iter())
            .flat_map(|bytes| bytes.iter())
            .filter(|&&byte| byte == b'\n')
            .take(MAX_DIFF_LINES + 1)
            .count();
        if lines > MAX_DIFF_LINES {
            self.excluded += 1;
            return retain_entry(
                &mut self.entries,
                &mut self.entry_bytes,
                entry_cost,
                unavailable(path, "diff_line_resource_excluded"),
            );
        }
        let sides = match (old.is_some(), new.is_some()) {
            (_, false) => ChangeSides::Removed,
            (false, true) => ChangeSides::Added,
            (true, true) => ChangeSides::Modified,
        };
        let status = path_status(self.conn, path, current, sides)?;
        if matches!(
            status.as_str(),
            "coverage_changed"
                | "ignored_or_excluded"
                | "absent_from_published_coverage"
                | "coverage_unknown"
        ) {
            self.excluded += 1;
        }
        let (spans, spans_truncated) =
            changed_spans(path, old.as_deref(), new.as_deref(), self.target)?;
        self.truncated |= spans_truncated;
        self.emit_spans(
            path,
            &status,
            entry_cost,
            old_file,
            old.as_deref(),
            current,
            new.as_deref(),
            spans,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "emits preimage/postimage entries from one path diff without extra allocations"
    )]
    fn emit_spans(
        &mut self,
        path: &str,
        status: &str,
        entry_cost: usize,
        old_file: Option<&TreeFile>,
        old: Option<&[u8]>,
        current: Option<&(Option<String>, String)>,
        new: Option<&[u8]>,
        spans: Vec<super::ChangedSpans>,
    ) -> Result<()> {
        for (before, after, correspondence) in spans {
            if self.entries.len() + usize::from(before.is_some()) + usize::from(after.is_some())
                > results::MAX_HITS
            {
                self.truncated = true;
                break;
            }
            if let (Some(span), Some(file), Some(old_bytes)) = (before, old_file, old) {
                retain_entry(
                    &mut self.entries,
                    &mut self.entry_bytes,
                    entry_cost + status.len() + correspondence.len(),
                    ResultEntry::Change(Box::new(ChangeEntry {
                        handle: String::new(),
                        name: path.to_owned(),
                        status: status.to_owned(),
                        before: Some(HistoricalSource {
                            repository: self.repository.to_owned(),
                            commit: self.revision.clone(),
                            blob: file.oid.clone(),
                            revision: ContentRevision::of(old_bytes),
                            path: path.to_owned(),
                            span,
                        }),
                        after: None,
                        correspondence: correspondence.clone(),
                    })),
                )?;
            }
            if let (Some(span), Some(bytes)) = (after, new) {
                let hit = Hit::new(
                    path,
                    span.start_usize(),
                    span.end_usize(),
                    line_number(bytes, span.start_usize()),
                    line_number(
                        bytes,
                        span.end_usize().saturating_sub(1).max(span.start_usize()),
                    ),
                    path,
                    "source_region",
                )
                .with_revision(current.and_then(|(revision, _)| revision.as_deref()))
                .with_provenance(Some(format!(
                    "published_generation:{}:after",
                    self.publication.generation
                )))
                .with_resolution(Some(correspondence));
                retain_entry(
                    &mut self.entries,
                    &mut self.entry_bytes,
                    entry_cost + hit.resolution().map_or(0, str::len),
                    ResultEntry::LiveSource(hit),
                )?;
            }
        }
        Ok(())
    }
}

fn read_published_bytes(
    conn: &Connection,
    current: Option<&(Option<String>, String)>,
) -> Result<Option<Vec<u8>>> {
    current
        .and_then(|(revision, _)| revision.as_ref())
        .map(|revision| {
            let length: i64 = conn.query_row(
                "SELECT length FROM contents WHERE revision=?1",
                [revision],
                |row| row.get(0),
            )?;
            if !(length >= 0 && length <= crate::MAX_BLOB_BYTES as i64) {
                return Err(coded!(
                    HistoryResourceLimited,
                    "working tree source exceeds blob limit"
                )
                .into());
            }
            let stored = tp_index::store::read_content(conn, revision).map_err(|error| {
                if error.is_damaged_contents() {
                    coded!(
                        WorkingTreeUnavailable,
                        "published content identity mismatch"
                    )
                    .into()
                } else {
                    crate::HistoryError::from(error)
                }
            })?;
            let bytes = stored.ok_or_else(|| {
                HistoryError::from(coded!(
                    WorkingTreeUnavailable,
                    "published content is missing"
                ))
            })?;
            if ContentRevision::of(&bytes) != ContentRevision::parse(revision)? {
                return Err(coded!(
                    WorkingTreeUnavailable,
                    "published content identity mismatch"
                )
                .into());
            }
            Ok::<_, HistoryError>(bytes)
        })
        .transpose()
}

#[derive(Clone, Copy)]
enum ChangeSides {
    Added,
    Modified,
    Removed,
}

fn path_status(
    conn: &Connection,
    path: &str,
    current: Option<&(Option<String>, String)>,
    sides: ChangeSides,
) -> Result<String> {
    if current.is_some() && matches!(sides, ChangeSides::Removed) {
        Ok("coverage_changed".to_owned())
    } else if current.is_none() {
        let observed: Option<String> = conn
            .query_row(
                "SELECT value FROM publication_observations WHERE path=?1 ORDER BY generation DESC LIMIT 1",
                [path],
                |row| row.get(0),
            )
            .optional()?;
        Ok(observed
            .map(|value| {
                serde_json::from_str::<PublicationChange>(&value).map(|change| change.kind)
            })
            .transpose()?
            .unwrap_or_else(|| "absent_from_published_coverage".into()))
    } else if matches!(sides, ChangeSides::Added) {
        Ok("added".into())
    } else {
        Ok("modified".into())
    }
}
