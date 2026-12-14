//! Per-file regex matching and walker setup for live `re:` searches.
use super::LiveRegexCheckpoint;
use crate::{
    results::{Hit, MAX_HITS},
    search::{Query, snippets},
    source,
    store::Store,
};
use anyhow::Result;
use std::path::Path;

#[derive(Default)]
pub(super) struct LiveScanStats {
    pub(super) failures: usize,
    pub(super) excluded: usize,
    pub(super) walk_failures: usize,
    pub(super) walk_entries: usize,
    pub(super) checked: usize,
    unsearched_paths: Vec<String>,
}

impl LiveScanStats {
    pub(super) fn record_unsearched(&mut self, path: &str, reason: &str) {
        if self.unsearched_paths.len() >= 5 {
            return;
        }
        let label = format!("{path} ({reason})");
        if !self.unsearched_paths.contains(&label) {
            self.unsearched_paths.push(label);
        }
    }

    pub(super) fn write_coverage(self, coverage: &mut serde_json::Value) {
        coverage["live_checked_files"] = self.checked.into();
        coverage["live_read_failures"] = self.failures.into();
        coverage["live_excluded_files"] = self.excluded.into();
        coverage["live_walk_failures"] = self.walk_failures.into();
        if !self.unsearched_paths.is_empty() {
            coverage["unsearched_paths"] = self.unsearched_paths.into();
        }
    }
}

pub(super) fn live_regex_walker(store: &Store, cache: &Path) -> ignore::WalkBuilder {
    // Neither the index cache nor a worktree view's own cache is source.
    let caches = [cache, store.results_cache()]
        .map(|cache| cache.canonicalize().unwrap_or_else(|_| cache.to_owned()));
    let mut walker = ignore::WalkBuilder::new(&store.root);
    walker
        .hidden(false)
        .require_git(false)
        .follow_links(false)
        .sort_by_file_path(|a, b| a.cmp(b));
    walker.filter_entry(move |entry| {
        !caches.iter().any(|cache| entry.path().starts_with(cache))
            && (!entry.file_type().is_some_and(|kind| kind.is_dir())
                || !matches!(
                    entry.file_name().to_str(),
                    Some(".git" | "target" | "node_modules" | ".trufflepig")
                ))
    });
    walker
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal per-file regex scan helper carries borrowed matcher, counters, and checkpoint hook"
)]
pub(super) fn scan_file_matches(
    entry_path: &Path,
    path: &str,
    source: &[u8],
    regex: &regex::bytes::Regex,
    query: &Query,
    hits: &mut Vec<Hit>,
    truncated: &mut bool,
    match_iterations: &mut usize,
    checkpoint: &mut impl FnMut(&Path, LiveRegexCheckpoint) -> Result<()>,
) -> Result<()> {
    checkpoint(entry_path, LiveRegexCheckpoint::BeforeMatchScan)?;
    let mut matches = regex.find_iter(source);
    let first_match = matches.next();
    checkpoint(entry_path, LiveRegexCheckpoint::AfterMatchScan)?;
    let Some(first_match) = first_match else {
        return Ok(());
    };
    checkpoint(entry_path, LiveRegexCheckpoint::BeforeHash)?;
    let revision = blake3::hash(source).to_hex().to_string();
    checkpoint(entry_path, LiveRegexCheckpoint::AfterHash)?;
    let extraction = if query.kind.is_empty() {
        None
    } else {
        checkpoint(entry_path, LiveRegexCheckpoint::BeforeExtract)?;
        let extraction = Some(tp_extract::extract(path, source));
        checkpoint(entry_path, LiveRegexCheckpoint::AfterExtract)?;
        extraction
    };
    // One hit per matching line: later matches on the same line add nothing.
    let mut previous_line = None;
    for matched in std::iter::once(first_match).chain(matches) {
        checkpoint(entry_path, LiveRegexCheckpoint::RegexMatch)?;
        *match_iterations += 1;
        if (*match_iterations).is_multiple_of(64) {
            checkpoint(entry_path, LiveRegexCheckpoint::MatchBatch)?;
        }
        let (start_line, end_line) = source::line_span(source, matched.start(), matched.end());
        if previous_line == Some(start_line) {
            continue;
        }
        let definition = extraction.as_ref().and_then(|e| {
            e.definitions
                .iter()
                .filter(|d| {
                    d.start <= matched.start()
                        && d.end >= matched.end()
                        && (query.kind.is_empty() || query.kind == d.kind)
                })
                .min_by_key(|d| d.end - d.start)
        });
        if !query.kind.is_empty() && definition.is_none() {
            continue;
        }
        if hits.len() >= MAX_HITS {
            *truncated = true;
            break;
        }
        previous_line = Some(start_line);
        hits.push(Hit {
            handle: String::new(),
            path: path.to_owned(),
            revision: Some(revision.clone()),
            start: matched.start(),
            end: matched.end(),
            start_line,
            end_line,
            name: String::from_utf8_lossy(matched.as_bytes())
                .chars()
                .take(96)
                .collect(),
            kind: definition
                .map(|d| d.kind.clone())
                .unwrap_or_else(|| "region".into()),
            container: definition.map(|d| d.name.clone()),
            provenance: Some("live_regex".into()),
            resolution: None,
            candidates: Vec::new(),
            target: None,
            repeats: None,
            snippet: snippets::preview(source, matched.start(), matched.end(), start_line, &[], ""),
            differs: false,
        });
    }
    Ok(())
}
