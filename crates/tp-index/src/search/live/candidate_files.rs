//! Lists the files a live scan reads. Directories that no `file:` prefix can
//! reach are never opened; ignore rules still apply from the root down.
use super::{ScanPoll, ScanStop};
use crate::{
    index_error::Result,
    search::{BoundPathFilter, Query, path_prior::PathPrior},
    store::Store,
};
use std::path::Path;
use tp_kernel::path_codec::encode_path;

pub(super) const FAILED_PATH_SAMPLE: usize = 5;
/// Walked entries between polls.
pub(super) const WALK_POLL_ENTRIES: usize = 256;

#[derive(Debug, Default)]
pub(super) struct CandidateFiles {
    /// Encoded root-relative paths in reading order: sources, tests, docs, each by path.
    pub paths: Vec<String>,
    pub walk_failures: usize,
    pub failed_paths: Vec<String>,
    pub stop: Option<ScanStop>,
    /// Eligible files already listed when the walk stopped before scanning.
    pub listed_before_stop: usize,
}

impl CandidateFiles {
    pub(super) fn list(
        store: &Store,
        query: &Query,
        paths: &BoundPathFilter,
        cache: &Path,
        prior: &PathPrior,
        poll: &ScanPoll<'_>,
    ) -> Result<Self> {
        let mut files = Self::default();
        // Keep each sort key with its path so sorting never clones the path.
        let mut candidates = Vec::new();
        for (index, entry) in walker(store, paths, cache).build().enumerate() {
            if index % WALK_POLL_ENTRIES == 0
                && let Some(stop) = poll(None)
            {
                files.stop = Some(stop);
                files.listed_before_stop = candidates.len();
                return Ok(files);
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    files.record_failure(&error, &store.root);
                    continue;
                }
            };
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                continue;
            }
            let path = encode_path(entry.path().strip_prefix(&store.root)?);
            if paths.matches(&path)
                && (query.language.is_empty() || query.language == tp_extract::language(&path))
            {
                candidates.push((prior.reading_class(&path), path));
            }
        }
        candidates.sort_unstable();
        files.paths = candidates.into_iter().map(|(_, path)| path).collect();
        Ok(files)
    }

    fn record_failure(&mut self, error: &ignore::Error, root: &Path) {
        self.walk_failures += 1;
        if self.failed_paths.len() < FAILED_PATH_SAMPLE
            && let Some(path) = crate::search::stateless::walk_error_path(error, root)
        {
            self.failed_paths.push(format!("{path} (walk_error)"));
        }
    }
}

fn walker(store: &Store, paths: &BoundPathFilter, cache: &Path) -> ignore::WalkBuilder {
    // Neither the index cache nor a worktree view's own cache is source.
    let root = store.root.clone();
    let mut caches = Vec::with_capacity(2);
    for path in [cache, store.results_cache()] {
        let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
        if (path.starts_with(&root) || root.starts_with(&path)) && !caches.contains(&path) {
            caches.push(path);
        }
    }
    let paths = paths.clone();
    let mut walker = ignore::WalkBuilder::new(&store.root);
    walker.hidden(false).require_git(false).follow_links(false);
    walker.filter_entry(move |entry| {
        if caches.iter().any(|cache| entry.path().starts_with(cache)) {
            return false;
        }
        if !entry.file_type().is_some_and(|kind| kind.is_dir()) {
            return true;
        }
        if matches!(
            entry.file_name().to_str(),
            Some(".git" | "target" | "node_modules" | ".trufflepig")
        ) {
            return false;
        }
        entry.path().strip_prefix(&root).is_ok_and(|relative| {
            paths.is_empty()
                || relative.as_os_str().is_empty()
                || paths.may_hold(&encode_path(relative))
        })
    });
    walker
}
