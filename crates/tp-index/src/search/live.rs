mod live_scan;

use super::{BoundPathFilter, Query};
use crate::{results::Hit, source, store::Store};
use anyhow::{Result, bail};
use live_scan::{LiveScanStats, live_regex_walker, scan_file_matches};
use std::path::Path;
use tp_kernel::coded_error::CodedContext;
use tp_runtime::query_deadline::QueryDeadline;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiveRegexCheckpoint {
    BeforeCompile,
    WalkEntry,
    WalkBatch,
    BeforeRead,
    AfterRead,
    BeforeMatchScan,
    AfterMatchScan,
    BeforeHash,
    AfterHash,
    BeforeExtract,
    AfterExtract,
    RegexMatch,
    MatchBatch,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal live regex lane takes borrowed search inputs and mutable output buffers"
)]
pub(super) fn live_regex(
    store: &Store,
    query: &Query,
    paths: &BoundPathFilter,
    cache: &std::path::Path,
    hits: &mut Vec<Hit>,
    coverage: &mut serde_json::Value,
    truncated: &mut bool,
    deadline: &QueryDeadline,
) -> Result<()> {
    live_regex_with_checkpoint(
        store,
        query,
        paths,
        cache,
        hits,
        coverage,
        truncated,
        &mut |_, checkpoint| check_live_deadline(deadline, checkpoint),
    )
}

fn check_live_deadline(deadline: &QueryDeadline, checkpoint: LiveRegexCheckpoint) -> Result<()> {
    let expired = match checkpoint {
        LiveRegexCheckpoint::BeforeCompile
        | LiveRegexCheckpoint::WalkBatch
        | LiveRegexCheckpoint::BeforeRead
        | LiveRegexCheckpoint::MatchBatch => deadline.expired(),
        _ => deadline.time_expired(),
    };
    if expired {
        bail!(coded!(
            TimedOut,
            "live regex deadline expired or client disconnected"
        ));
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal checkpoint hook mirrors live_regex arguments for deadline testing"
)]
fn live_regex_with_checkpoint(
    store: &Store,
    query: &Query,
    paths: &BoundPathFilter,
    cache: &std::path::Path,
    hits: &mut Vec<Hit>,
    coverage: &mut serde_json::Value,
    truncated: &mut bool,
    checkpoint: &mut impl FnMut(&Path, LiveRegexCheckpoint) -> Result<()>,
) -> Result<()> {
    let result = live_regex_scan(
        store, query, paths, cache, hits, coverage, truncated, checkpoint,
    );
    match result {
        Err(error) if tp_kernel::coded_error::ErrorCode::TimedOut.is_code_of(&error) => Err(error
            .with_coded_context(|| {
                coded!(
                    TimedOut,
                    "live regex scan incomplete; discarded {} partial hits",
                    hits.len()
                )
            })),
        result => result,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal scan loop mirrors live_regex_with_checkpoint arguments"
)]
fn live_regex_scan(
    store: &Store,
    query: &Query,
    paths: &BoundPathFilter,
    cache: &std::path::Path,
    hits: &mut Vec<Hit>,
    coverage: &mut serde_json::Value,
    truncated: &mut bool,
    checkpoint: &mut impl FnMut(&Path, LiveRegexCheckpoint) -> Result<()>,
) -> Result<()> {
    // Line anchors match at every line, as in grep.
    checkpoint(&store.root, LiveRegexCheckpoint::BeforeCompile)?;
    let regex = regex::bytes::RegexBuilder::new(&query.text)
        .multi_line(true)
        .size_limit(8 * 1024 * 1024)
        .build()?;
    let mut stats = LiveScanStats::default();
    let mut match_iterations = 0usize;
    let walker = live_regex_walker(store, cache);
    for entry in walker.build() {
        let checkpoint_path = entry
            .as_ref()
            .map(|entry| entry.path())
            .unwrap_or_else(|_| store.root.as_path());
        checkpoint(checkpoint_path, LiveRegexCheckpoint::WalkEntry)?;
        // Filter-rejected entries never reach a read, so poll the peer on a walk cadence too.
        stats.walk_entries += 1;
        if stats.walk_entries.is_multiple_of(1024) {
            checkpoint(checkpoint_path, LiveRegexCheckpoint::WalkBatch)?;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                stats.walk_failures += 1;
                if let Some(path) = super::stateless::walk_error_path(&error, &store.root) {
                    stats.record_unsearched(&path, "walk_error");
                }
                continue;
            }
        };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let relative = entry.path().strip_prefix(&store.root)?;
        let path = tp_kernel::path_codec::encode_path(relative);
        let language = tp_extract::language(&path);
        if !paths.matches(&path) || (!query.language.is_empty() && query.language != language) {
            continue;
        }
        // Oversized and binary files are excluded by contract, not unsearched.
        checkpoint(entry.path(), LiveRegexCheckpoint::BeforeRead)?;
        let read = source::read_contained(&store.root, relative, source::MAX_READ_BYTES);
        checkpoint(entry.path(), LiveRegexCheckpoint::AfterRead)?;
        let source = match read {
            Ok(bytes) => bytes,
            Err(error) if tp_kernel::coded_error::ErrorCode::SourceExcluded.is_code_of(&error) => {
                stats.excluded += 1;
                continue;
            }
            Err(_) => {
                stats.failures += 1;
                stats.record_unsearched(&path, "read_error");
                continue;
            }
        };
        if source.contains(&0) {
            stats.excluded += 1;
            continue;
        }
        stats.checked += 1;
        scan_file_matches(
            entry.path(),
            &path,
            &source,
            &regex,
            query,
            hits,
            truncated,
            &mut match_iterations,
            checkpoint,
        )?;
        if *truncated {
            break;
        }
    }
    stats.write_coverage(coverage);
    Ok(())
}

#[cfg(test)]
mod tests;
