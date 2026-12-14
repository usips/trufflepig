//! Worktree-current `refs` updates when a linked worktree reads through its
//! parent index: prefilters divergent files by target identifier before the
//! 64-file extraction cap, replaces changed files, and flags cross-file edits.
use super::{
    MAX_PREFILTER_BYTES, MAX_PREFILTERED_FILES, MAX_RECHECKED_FILES, UnsearchedTracker,
    WorktreeBytes, WorktreeSymbols, check_deadline, path_missing, query_admits_path,
    read_worktree_bytes, unextractable,
};
use crate::workspace::home_index::{
    ParentFallback, WorktreeDivergence, hit_verification::WorktreeHashes,
};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use tp_index::{
    results::Hit,
    search::{self, Query},
    source,
    store::Store,
};
use tp_kernel::{coded_error::ErrorCode, path_codec::decode_path};
use tp_runtime::query_deadline::QueryDeadline;

impl ParentFallback {
    /// Updates `parent` reference sites against worktree bytes and discovers
    /// newly added sites in divergent files.
    #[expect(
        clippy::too_many_lines,
        reason = "single worktree reference recheck and divergent-file discovery pass"
    )]
    pub(super) fn worktree_refs(
        &mut self,
        store: &Store,
        query: &Query,
        parent: Vec<Hit>,
        hashes: &mut WorktreeHashes,
        deadline: &QueryDeadline,
    ) -> Result<WorktreeSymbols> {
        check_deadline(deadline)?;
        let root = &store.root;
        if parent.is_empty() {
            self.divergence = WorktreeDivergence::refresh(
                store.index_root(),
                root,
                store.results_cache(),
                store.generation()?,
            );
        }
        let paths = query.path.bind(&store.conn).ok();
        let divergent: Vec<&str> = self
            .divergence
            .paths
            .iter()
            .filter(|path| query_admits_path(query, paths.as_ref(), path))
            .map(String::as_str)
            .collect();
        let parent_paths: HashSet<&str> = parent.iter().map(|hit| hit.path.as_ref()).collect();
        let remaining = deadline.remaining();
        let recheck_deadline = deadline.capped(remaining.saturating_sub(remaining / 4));
        let cross_file = search::refs_requires_cross_file_resolution(query);
        let mut prefilter =
            search::LiteralPrefilter::for_name(search::reference_target_name(query));
        let mut changed: Vec<(String, Option<Vec<u8>>)> =
            Vec::with_capacity(divergent.len().min(MAX_RECHECKED_FILES));
        let mut selected: HashSet<String> =
            HashSet::with_capacity(divergent.len().min(MAX_RECHECKED_FILES));
        let mut replaced = HashSet::new();
        let mut unextractable_paths = HashSet::new();
        let mut unsearched = UnsearchedTracker::new(self.divergence.complete);

        let mut scanned_files = 0usize;
        let mut scanned_bytes = 0usize;
        for (index, &path) in divergent.iter().enumerate() {
            if recheck_deadline.expired() {
                for &rest in &divergent[index..] {
                    unsearched.record(rest, "deadline");
                }
                break;
            }
            if prefilter.is_some() && scanned_files == MAX_PREFILTERED_FILES {
                for &rest in &divergent[index..] {
                    unsearched.record(rest, "prefilter_file_cap");
                }
                break;
            }
            if prefilter.is_none() && !cross_file {
                if changed.len() < MAX_RECHECKED_FILES {
                    selected.insert(path.to_owned());
                    changed.push((path.to_owned(), None));
                } else {
                    unsearched.record(path, "recheck_cap");
                }
                continue;
            }
            let read = decode_path(path)
                .map_err(tp_index::IndexError::from)
                .and_then(|relative| {
                    source::read_contained(root, &relative, source::MAX_READ_BYTES)
                });
            let bytes = match read {
                Ok(bytes) => bytes,
                Err(error) if path_missing(&error) => {
                    replaced.insert(path.to_owned());
                    continue;
                }
                Err(error) if ErrorCode::SourceExcluded.matches(&error) => {
                    unextractable_paths.insert(path.to_owned());
                    unsearched.record(path, "oversized");
                    continue;
                }
                Err(_) => {
                    unextractable_paths.insert(path.to_owned());
                    unsearched.record(path, "read_error");
                    continue;
                }
            };
            let next_bytes = scanned_bytes.saturating_add(bytes.len());
            if next_bytes > MAX_PREFILTER_BYTES {
                for &rest in &divergent[index..] {
                    unsearched.record(rest, "prefilter_byte_cap");
                }
                break;
            }
            scanned_files += 1;
            scanned_bytes = next_bytes;
            if bytes.contains(&0) {
                if parent_paths.contains(path) {
                    unextractable_paths.insert(path.to_owned());
                    unsearched.record(path, "binary");
                } else {
                    replaced.insert(path.to_owned());
                }
                continue;
            }
            if let Some(prefilter) = prefilter.as_mut()
                && !prefilter.admits(path, &bytes)
            {
                replaced.insert(path.to_owned());
                continue;
            }
            if cross_file {
                unextractable_paths.insert(path.to_owned());
                unsearched.record(path, "cross_file_refs");
                continue;
            }
            if changed.len() < MAX_RECHECKED_FILES {
                selected.insert(path.to_owned());
                changed.push((path.to_owned(), Some(bytes)));
            } else {
                unsearched.record(path, "recheck_cap");
            }
        }

        for hit in &parent {
            let hit_path = hit.path.as_ref();
            if selected.contains(hit_path)
                || replaced.contains(hit_path)
                || unextractable_paths.contains(hit_path)
                || unsearched.paths.contains(hit_path)
            {
                continue;
            }
            match hashes.check(root, hit_path, hit.revision()) {
                Some(true) => {}
                Some(false) if cross_file => {
                    let read = decode_path(hit_path)
                        .map_err(tp_index::IndexError::from)
                        .and_then(|relative| {
                            source::read_contained(root, &relative, source::MAX_READ_BYTES)
                        });
                    match read {
                        Err(error) if path_missing(&error) => {
                            replaced.insert(hit_path.to_owned());
                        }
                        Ok(bytes)
                            if !bytes.contains(&0)
                                && prefilter
                                    .as_mut()
                                    .is_some_and(|pf| !pf.admits(hit_path, &bytes)) =>
                        {
                            replaced.insert(hit_path.to_owned());
                        }
                        _ => {
                            unextractable_paths.insert(hit_path.to_owned());
                            unsearched.record(hit_path, "cross_file_refs");
                        }
                    }
                }
                Some(false) if changed.len() < MAX_RECHECKED_FILES => {
                    selected.insert(hit_path.to_owned());
                    changed.push((hit_path.to_owned(), None));
                }
                Some(false) => {
                    unsearched.record(hit_path, "recheck_cap");
                }
                None => {
                    unsearched.record_unknown(hit_path, "hash_cap");
                    break;
                }
            }
        }

        let changed_order: Vec<String> = changed.iter().map(|(path, _)| path.clone()).collect();
        let mut current_by_path: HashMap<String, Vec<Hit>> = HashMap::with_capacity(changed.len());
        let mut truncated = false;
        for (path, prefetched) in changed {
            if recheck_deadline.expired() {
                unextractable_paths.insert(path.clone());
                unsearched.record(&path, "deadline");
                continue;
            }
            let bytes = match read_worktree_bytes(root, &path, prefetched) {
                WorktreeBytes::Text(bytes) => bytes,
                WorktreeBytes::Missing => {
                    replaced.insert(path);
                    continue;
                }
                WorktreeBytes::Binary => {
                    if parent_paths.contains(path.as_str()) {
                        unextractable_paths.insert(path.clone());
                        unsearched.record(&path, "binary");
                    } else {
                        replaced.insert(path);
                    }
                    continue;
                }
                WorktreeBytes::Oversized => {
                    unextractable_paths.insert(path.clone());
                    unsearched.record(&path, "oversized");
                    continue;
                }
                WorktreeBytes::ReadError => {
                    unextractable_paths.insert(path.clone());
                    unsearched.record(&path, "read_error");
                    continue;
                }
            };
            match current_refs_hits(store, &path, &bytes, query, &recheck_deadline) {
                Ok((hits, file_truncated)) => {
                    truncated |= file_truncated;
                    current_by_path.insert(path.clone(), hits);
                    replaced.insert(path);
                }
                Err(error) if unextractable(&error) => {
                    unextractable_paths.insert(path.clone());
                    unsearched.record(&path, "unextractable");
                }
                Err(_) => {
                    unextractable_paths.insert(path.clone());
                    unsearched.record(&path, "read_error");
                }
            }
        }

        let mut emitted = HashSet::with_capacity(replaced.len());
        let mut hits = Vec::with_capacity(parent.len());
        for hit in parent {
            if replaced.contains(hit.path.as_ref()) {
                if emitted.insert(hit.path.as_ref().to_owned()) {
                    hits.extend(
                        current_by_path
                            .remove(hit.path.as_ref())
                            .unwrap_or_default(),
                    );
                }
            } else {
                hits.push(hit);
            }
        }
        let mut added = Vec::new();
        for path in changed_order {
            if replaced.contains(&path) && emitted.insert(path.clone()) {
                added.extend(current_by_path.remove(&path).unwrap_or_default());
            }
        }
        added.sort_by(|left, right| {
            (
                search::reference_hit_tier(left),
                left.path.as_ref(),
                left.start_line,
                left.start,
            )
                .cmp(&(
                    search::reference_hit_tier(right),
                    right.path.as_ref(),
                    right.start_line,
                    right.start,
                ))
        });
        let (decls, others): (Vec<_>, Vec<_>) = added
            .into_iter()
            .partition(|hit| search::reference_hit_tier(hit) == 0);
        if !decls.is_empty() {
            let insert_at = hits
                .iter()
                .position(|hit| search::reference_hit_tier(hit) > 0)
                .unwrap_or(hits.len());
            hits.splice(insert_at..insert_at, decls);
        }
        hits.extend(others);

        replaced.extend(unextractable_paths);
        Ok(WorktreeSymbols {
            hits,
            changed: replaced,
            incomplete: unsearched.incomplete,
            unsearched_paths: unsearched.count,
            unsearched_paths_exact: unsearched.exact,
            unsearched_sample: unsearched.sample,
            truncated,
        })
    }
}

/// Extracts current reference sites from one changed worktree file.
fn current_refs_hits(
    store: &Store,
    path: &str,
    bytes: &[u8],
    query: &Query,
    deadline: &QueryDeadline,
) -> Result<(Vec<Hit>, bool)> {
    check_deadline(deadline)?;
    let extraction = source::usable_extraction(path, tp_extract::extract(path, bytes))?;
    check_deadline(deadline)?;
    let (mut hits, truncated) =
        search::refs_current_file(store, query, path, bytes, &extraction, deadline)?;
    for hit in &mut hits {
        let current = hit.provenance().unwrap_or("refs");
        let base = current.strip_prefix("current_source:").unwrap_or(current);
        let updated = format!("worktree_current:{base}");
        hit.set_provenance(Some(updated));
    }
    Ok((hits, truncated))
}
