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
const WALK_POLL_ENTRIES: usize = 256;

#[derive(Debug, Default)]
pub(super) struct CandidateFiles {
    /// Encoded root-relative paths in reading order: sources, tests, docs, each by path.
    pub paths: Vec<String>,
    pub walk_failures: usize,
    pub failed_paths: Vec<String>,
    pub stop: Option<ScanStop>,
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
        for (index, entry) in walker(store, paths, cache).build().enumerate() {
            if index % WALK_POLL_ENTRIES == 0
                && let Some(stop) = poll(None)
            {
                files.stop = Some(stop);
                break;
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
                files.paths.push(path);
            }
        }
        files
            .paths
            .sort_by_cached_key(|path| (prior.reading_class(path), path.clone()));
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
    let caches = [cache, store.results_cache()]
        .map(|cache| cache.canonicalize().unwrap_or_else(|_| cache.to_owned()));
    let root = store.root.clone();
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
            relative.as_os_str().is_empty() || paths.may_hold(&encode_path(relative))
        })
    });
    walker
}
