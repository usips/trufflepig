//! Verify published-index candidates against bounded current-source snapshots.
use super::{
    LiteralPrefilter, Query, reference_target_name, refs_current_file,
    refs_requires_cross_file_resolution, search_current_file, semantic_representative,
};
use crate::{results::Hit, source, store::Store};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use tp_extract::Extraction;
use tp_kernel::coded_error::{CodedContext, ErrorCode};
use tp_kernel::{identity::ContentRevision, path_codec::decode_path};
use tp_runtime::query_deadline::QueryDeadline;

const MAX_CHECKED_FILES: usize = 128;
const MAX_REEXTRACTED_FILES: usize = 64;
const UNSEARCHED_PATH_SAMPLE: usize = 5;

/// Replaces stale candidates in rank order without changing the published index.
pub(super) fn recheck(
    store: &Store,
    query: &Query,
    hits: &mut Vec<Hit>,
    coverage: &mut serde_json::Value,
    truncated: &mut bool,
    deadline: &QueryDeadline,
) -> Result<()> {
    recheck_with_current_search(
        store,
        query,
        hits,
        coverage,
        truncated,
        deadline,
        |store, query, path, bytes, extraction, deadline| {
            search_current_file(store, query, path, bytes, extraction, deadline)
        },
    )
}

fn recheck_with_current_search(
    store: &Store,
    query: &Query,
    hits: &mut Vec<Hit>,
    coverage: &mut serde_json::Value,
    truncated: &mut bool,
    deadline: &QueryDeadline,
    mut current_search: impl FnMut(
        &Store,
        &Query,
        &str,
        &[u8],
        &Extraction,
        &QueryDeadline,
    ) -> Result<(Vec<Hit>, bool)>,
) -> Result<()> {
    let mut checked = HashSet::with_capacity(hits.len().min(MAX_CHECKED_FILES));
    let mut replacements: HashMap<String, Vec<Hit>> =
        HashMap::with_capacity(MAX_REEXTRACTED_FILES.min(hits.len()));
    let mut unverified = UnverifiedPaths::default();
    let mut reextracted = 0;
    let mut semantic_unverified = 0;
    for hit in hits.iter() {
        check_recheck_deadline(deadline)?;
        let Some(revision) = hit.revision.as_deref() else {
            continue;
        };
        let Some(bytes) = load_changed_source(
            store,
            hit.path.as_str(),
            revision,
            &mut checked,
            &mut replacements,
            &mut unverified,
        ) else {
            continue;
        };
        if reextracted == MAX_REEXTRACTED_FILES {
            unverified.record(hit.path.as_str(), "recheck_cap");
            continue;
        }
        reextracted += 1;
        let current = source::usable_extraction(&hit.path, tp_extract::extract(&hit.path, &bytes))
            .and_then(|extraction| {
                let (mut current, incomplete) =
                    current_search(store, query, &hit.path, &bytes, &extraction, deadline)?;
                let semantic = hits.iter().any(|candidate| {
                    candidate.path == hit.path
                        && candidate.provenance.as_deref() == Some("semantic")
                });
                if semantic {
                    semantic_unverified += 1;
                    if let Some(candidate) =
                        semantic_representative(query, &hit.path, &bytes, &extraction)
                    {
                        current.push(candidate);
                    }
                }
                Ok((current, incomplete))
            });
        record_reextract_outcome(
            hit.path.as_str(),
            current,
            truncated,
            &mut replacements,
            &mut unverified,
        )?;
    }
    let unsearched = unverified.len();
    unverified.apply_coverage(coverage, truncated);
    let semantic_currentness_unknown = matches!(
        coverage["semantic_status"].as_str(),
        Some("ready" | "partial")
    ) && (!replacements.is_empty() || unsearched > 0);
    if semantic_currentness_unknown {
        semantic_unverified = replacements.len() + unsearched;
    }
    if semantic_unverified > 0 {
        coverage["current_source_semantic"] =
            serde_json::json!({"status":"unverified", "files":semantic_unverified});
        coverage["semantic_status"] = "partial".into();
    }
    apply_hit_replacements(hits, replacements, &unverified.paths);
    Ok(())
}

/// Verifies indexed `refs` hits against current disk bytes: drops deleted or
/// removed sites, replaces changed unqualified files, and flags overflow,
/// unextractable, or cross-file-qualified edits as `differs` + partial.
pub(super) fn recheck_references(
    store: &Store,
    query: &Query,
    hits: &mut Vec<Hit>,
    coverage: &mut serde_json::Value,
    truncated: &mut bool,
    deadline: &QueryDeadline,
) -> Result<()> {
    recheck_references_with_current(
        store,
        query,
        hits,
        coverage,
        truncated,
        deadline,
        |store, query, path, bytes, extraction, deadline| {
            refs_current_file(store, query, path, bytes, extraction, deadline)
        },
    )
}

fn recheck_references_with_current(
    store: &Store,
    query: &Query,
    hits: &mut Vec<Hit>,
    coverage: &mut serde_json::Value,
    truncated: &mut bool,
    deadline: &QueryDeadline,
    mut current_refs: impl FnMut(
        &Store,
        &Query,
        &str,
        &[u8],
        &Extraction,
        &QueryDeadline,
    ) -> Result<(Vec<Hit>, bool)>,
) -> Result<()> {
    if hits.is_empty() {
        return Ok(());
    }
    let cross_file = refs_requires_cross_file_resolution(query);
    let mut prefilter = LiteralPrefilter::for_name(reference_target_name(query));
    let mut checked = HashSet::with_capacity(hits.len().min(MAX_CHECKED_FILES));
    let mut replacements: HashMap<String, Vec<Hit>> =
        HashMap::with_capacity(MAX_REEXTRACTED_FILES.min(hits.len()));
    let mut unverified = UnverifiedPaths::default();
    let mut reextracted = 0;
    for hit in hits.iter() {
        check_recheck_deadline(deadline)?;
        let Some(revision) = hit.revision.as_deref() else {
            continue;
        };
        let Some(bytes) = load_changed_source(
            store,
            hit.path.as_str(),
            revision,
            &mut checked,
            &mut replacements,
            &mut unverified,
        ) else {
            continue;
        };
        if let Some(prefilter) = prefilter.as_mut()
            && !prefilter.admits(&hit.path, &bytes)
        {
            replacements.insert(hit.path.clone(), Vec::new());
            continue;
        }
        if cross_file {
            unverified.record(hit.path.as_str(), "cross_file_refs");
            continue;
        }
        if reextracted == MAX_REEXTRACTED_FILES {
            unverified.record(hit.path.as_str(), "recheck_cap");
            continue;
        }
        reextracted += 1;
        let current = source::usable_extraction(&hit.path, tp_extract::extract(&hit.path, &bytes))
            .and_then(|extraction| {
                current_refs(store, query, &hit.path, &bytes, &extraction, deadline)
            });
        record_reextract_outcome(
            hit.path.as_str(),
            current,
            truncated,
            &mut replacements,
            &mut unverified,
        )?;
    }
    unverified.apply_coverage(coverage, truncated);
    apply_hit_replacements(hits, replacements, &unverified.paths);
    Ok(())
}

#[derive(Default)]
struct UnverifiedPaths {
    paths: HashSet<String>,
    sample: Vec<String>,
}

impl UnverifiedPaths {
    fn record(&mut self, path: &str, reason: &'static str) {
        if self.paths.insert(path.to_owned()) && self.sample.len() < UNSEARCHED_PATH_SAMPLE {
            self.sample.push(format!("{path} ({reason})"));
        }
    }

    fn len(&self) -> usize {
        self.paths.len()
    }

    fn apply_coverage(&self, coverage: &mut serde_json::Value, truncated: &mut bool) {
        let unsearched = self.paths.len();
        if unsearched > 0 {
            *truncated = true;
            coverage["current_source_unsearched"] = unsearched.into();
            coverage["current_source_recheck"] =
                serde_json::json!({"status":"incomplete", "unsearched_paths":unsearched});
            if !self.sample.is_empty() {
                coverage["unsearched_paths"] = self.sample.clone().into();
            }
        }
    }
}

fn check_recheck_deadline(deadline: &QueryDeadline) -> Result<()> {
    if deadline.expired() {
        anyhow::bail!(
            coded!(TimedOut, "current-source recheck deadline expired")
                .with_detail(tp_kernel::coded_error::CodeDetail::CurrentSourceRecheck)
        );
    }
    Ok(())
}

fn load_changed_source<'a>(
    store: &Store,
    path: &'a str,
    revision: &str,
    checked: &mut HashSet<&'a str>,
    replacements: &mut HashMap<String, Vec<Hit>>,
    unverified: &mut UnverifiedPaths,
) -> Option<Vec<u8>> {
    if !checked.insert(path) {
        return None;
    }
    if checked.len() > MAX_CHECKED_FILES {
        unverified.record(path, "check_cap");
        return None;
    }
    let read = decode_path(path)
        .and_then(|decoded| source::read_contained(&store.root, &decoded, source::MAX_READ_BYTES));
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(error) if missing(&error) => {
            replacements.insert(path.to_owned(), Vec::new());
            return None;
        }
        Err(error) if ErrorCode::SourceExcluded.is_code_of(&error) => {
            unverified.record(path, "oversized");
            return None;
        }
        Err(_) => {
            unverified.record(path, "read_error");
            return None;
        }
    };
    if ContentRevision::of(&bytes).to_string() == revision {
        return None;
    }
    if bytes.contains(&0) {
        unverified.record(path, "binary");
        return None;
    }
    Some(bytes)
}

fn record_reextract_outcome(
    path: &str,
    current: Result<(Vec<Hit>, bool)>,
    truncated: &mut bool,
    replacements: &mut HashMap<String, Vec<Hit>>,
    unverified: &mut UnverifiedPaths,
) -> Result<()> {
    match current {
        Ok((current, incomplete)) => {
            *truncated |= incomplete;
            replacements.insert(path.to_owned(), current);
            Ok(())
        }
        Err(error) if current_search_timed_out(&error) => Err(error.with_coded_context(|| {
            coded!(TimedOut, "current-source recheck interrupted")
                .with_detail(tp_kernel::coded_error::CodeDetail::CurrentSourceRecheck)
        })),
        Err(_) => {
            unverified.record(path, "unextractable");
            Ok(())
        }
    }
}

fn apply_hit_replacements(
    hits: &mut Vec<Hit>,
    mut replacements: HashMap<String, Vec<Hit>>,
    unverified: &HashSet<String>,
) {
    let mut replaced = HashSet::with_capacity(replacements.len());
    let mut current_hits = Vec::with_capacity(hits.len());
    for mut hit in std::mem::take(hits) {
        if let Some(current) = replacements.remove(&hit.path) {
            replaced.insert(hit.path);
            current_hits.extend(current);
        } else if !replaced.contains(&hit.path) {
            hit.differs |= unverified.contains(&hit.path);
            current_hits.push(hit);
        }
    }
    *hits = current_hits;
}

/// A `timed_out` code in any layer: context may wrap the interrupted search.
fn current_search_timed_out(error: &anyhow::Error) -> bool {
    tp_kernel::coded_error::ErrorCode::TimedOut.is_anywhere_in(error)
}

fn missing(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    })
}

#[cfg(test)]
mod tests;
