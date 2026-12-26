//! Live `re:` search: list the files a query may read, match them on a bounded
//! set of threads, and order the hits. A scan stopped by its deadline keeps
//! what it found and counts the files it left unread; a cancelled one fails.
mod candidate_files;
mod declared_name;
mod live_scan;
mod scanned_files;

use super::{BoundPathFilter, Query, path_prior::PathPrior};
use crate::{
    index_error::Result,
    results::{Hit, MAX_HITS},
    store::Store,
};
use candidate_files::CandidateFiles;
use scanned_files::ScannedFiles;
use std::{path::Path, time::Duration};
use tp_runtime::query_deadline::QueryDeadline;

/// Coverage counters of files a live scan could not examine.
pub(super) const LIVE_UNSEARCHED: [&str; 3] = [
    "live_read_failures",
    "live_walk_failures",
    "live_unscanned_files",
];

/// Why a scan stops before reading every candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanStop {
    Deadline,
    Cancelled,
}

/// Polled between walked entries, files, and batches of matches; receives the
/// file about to be read, or `None` elsewhere.
type ScanPoll<'a> = dyn Fn(Option<&str>) -> Option<ScanStop> + Sync + 'a;

fn poll_deadline(deadline: &QueryDeadline) -> Option<ScanStop> {
    if deadline.cancelled() {
        Some(ScanStop::Cancelled)
    } else {
        deadline.time_expired().then_some(ScanStop::Deadline)
    }
}

/// Compiles a `re:` pattern; line anchors match at every line, as in grep.
pub(super) fn compile(pattern: &str) -> Result<regex::bytes::Regex> {
    Ok(regex::bytes::RegexBuilder::new(pattern)
        .multi_line(true)
        .size_limit(8 * 1024 * 1024)
        .build()?)
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal live regex lane takes borrowed search inputs and mutable output buffers"
)]
pub(super) fn live_regex(
    store: &Store,
    query: &Query,
    paths: &BoundPathFilter,
    cache: &Path,
    hits: &mut Vec<Hit>,
    coverage: &mut serde_json::Value,
    truncated: &mut bool,
    deadline: &QueryDeadline,
) -> Result<()> {
    if deadline.expired() {
        return Err(coded!(TimedOut, "live regex deadline expired before reading").into());
    }
    // The last quarter of the budget persists and renders what the scan found.
    let scan_deadline = deadline.capped(deadline.remaining().mul_f32(0.75));
    live_regex_polled(
        store,
        query,
        paths,
        cache,
        hits,
        coverage,
        truncated,
        &|_| poll_deadline(&scan_deadline),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal seam mirrors live_regex and lets tests stop the scan at a chosen file"
)]
fn live_regex_polled(
    store: &Store,
    query: &Query,
    paths: &BoundPathFilter,
    cache: &Path,
    hits: &mut Vec<Hit>,
    coverage: &mut serde_json::Value,
    truncated: &mut bool,
    poll: &ScanPoll<'_>,
) -> Result<()> {
    let regex = compile(&query.text)?;
    let prior = PathPrior::for_query(query);
    let files = CandidateFiles::list(store, query, paths, cache, &prior, poll)?;
    let scanned = live_scan::scan(
        &store.root,
        &files.paths,
        &regex,
        &query.kind,
        MAX_HITS,
        poll,
    );
    if files.stop.or(scanned.stop) == Some(ScanStop::Cancelled) {
        return Err(coded!(TimedOut, "live regex search was cancelled").into());
    }
    write_coverage(&files, &scanned, coverage);
    *truncated |= scanned.capped || files.stop.or(scanned.stop).is_some();
    hits.extend(ranked(scanned, &prior));
    Ok(())
}

/// Up to `limit` paths, in reading order, holding a match of `regex`; empty when
/// `budget` runs out before one is found.
pub(super) fn files_matching(
    store: &Store,
    query: &Query,
    paths: &BoundPathFilter,
    cache: &Path,
    regex: &regex::bytes::Regex,
    limit: usize,
    budget: &QueryDeadline,
) -> Result<Vec<String>> {
    let poll = |_: Option<&str>| poll_deadline(budget);
    let prior = PathPrior::for_query(query);
    let files = CandidateFiles::list(store, query, paths, cache, &prior, &poll)?;
    let scanned = live_scan::scan_first_matches(&store.root, &files.paths, regex, limit, &poll);
    let mut found: Vec<String> = Vec::with_capacity(limit);
    for matched in scanned.matches {
        if found.last().map(String::as_str) != Some(matched.hit.path.as_ref()) {
            found.push(matched.hit.path.into_string());
        }
    }
    found.truncate(limit);
    Ok(found)
}

/// Orders sources before tests before docs, and in each class the lines that
/// declare the whole matched name first; ties keep path and line order. Hits in
/// one file keep line order, as a reader of that file expects.
fn ranked(scanned: ScannedFiles, prior: &PathPrior) -> impl Iterator<Item = Hit> {
    let mut matches = scanned.matches;
    let one_file = matches
        .windows(2)
        .all(|pair| pair[0].hit.path == pair[1].hit.path);
    if !one_file {
        matches.sort_by_cached_key(|matched| {
            (prior.reading_class(&matched.hit.path), !matched.declares)
        });
    }
    matches.into_iter().map(|matched| matched.hit)
}

fn write_coverage(
    files: &CandidateFiles,
    scanned: &ScannedFiles,
    coverage: &mut serde_json::Value,
) {
    coverage["live_checked_files"] = scanned.checked.into();
    coverage["live_read_failures"] = scanned.failures.into();
    coverage["live_excluded_files"] = scanned.excluded.into();
    coverage["live_walk_failures"] = files.walk_failures.into();
    if files.stop.or(scanned.stop).is_some() {
        // An interrupted listing leaves an unknown number of files unlisted.
        let unread = files.listed_before_stop + scanned.unscanned;
        coverage["live_unscanned_files"] = unread.max(1).into();
        coverage["live_scan"] = serde_json::json!({
            "status": "incomplete",
            "reason": "deadline",
            "listed_every_file": files.stop.is_none(),
        });
    }
    let sample: Vec<&str> = files
        .failed_paths
        .iter()
        .chain(&scanned.failed_paths)
        .map(String::as_str)
        .take(candidate_files::FAILED_PATH_SAMPLE)
        .collect();
    if !sample.is_empty() {
        coverage["unsearched_paths"] = sample.into();
    }
}

/// Time allowed for explaining one empty answer.
pub(super) fn probe_budget(deadline: &QueryDeadline) -> QueryDeadline {
    deadline.capped((deadline.remaining() / 4).min(Duration::from_millis(1_500)))
}

#[cfg(test)]
mod tests;
