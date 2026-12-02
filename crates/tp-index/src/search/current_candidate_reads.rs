//! Verify published-index candidates against bounded current-source snapshots.
use super::{
    LiteralPrefilter, Query, reference_target_name, refs_current_file,
    refs_requires_cross_file_resolution, search_current_file, semantic_representative,
};
use crate::{results::Hit, source, store::Store};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use tp_core::coded_error::{CodedContext, ErrorCode};
use tp_core::{identity::ContentRevision, path_codec::decode_path, query_deadline::QueryDeadline};
use tp_extract::Extraction;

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
    let mut replacements = HashMap::with_capacity(MAX_REEXTRACTED_FILES.min(hits.len()));
    let mut unverified: HashSet<String> = HashSet::new();
    let mut unverified_sample: Vec<String> = Vec::new();
    let mut record_unverified = |path: &str, reason: &'static str| {
        if unverified.insert(path.to_owned()) && unverified_sample.len() < UNSEARCHED_PATH_SAMPLE {
            unverified_sample.push(format!("{path} ({reason})"));
        }
    };
    let mut reextracted = 0;
    let mut semantic_unverified = 0;
    for hit in hits.iter() {
        if deadline.expired() {
            anyhow::bail!(
                coded!(TimedOut, "current-source recheck deadline expired")
                    .with_detail(tp_core::coded_error::CodeDetail::CurrentSourceRecheck)
            );
        }
        let Some(revision) = hit.revision.as_deref() else {
            continue;
        };
        if !checked.insert(hit.path.as_str()) {
            continue;
        }
        if checked.len() > MAX_CHECKED_FILES {
            record_unverified(hit.path.as_str(), "check_cap");
            continue;
        }
        let read = decode_path(&hit.path)
            .and_then(|path| source::read_contained(&store.root, &path, source::MAX_READ_BYTES));
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(error) if missing(&error) => {
                replacements.insert(hit.path.as_str(), Vec::new());
                continue;
            }
            Err(error) if ErrorCode::SourceExcluded.is_code_of(&error) => {
                record_unverified(hit.path.as_str(), "oversized");
                continue;
            }
            Err(_) => {
                record_unverified(hit.path.as_str(), "read_error");
                continue;
            }
        };
        if ContentRevision::of(&bytes).to_string() == revision {
            continue;
        }
        if reextracted == MAX_REEXTRACTED_FILES {
            record_unverified(hit.path.as_str(), "recheck_cap");
            continue;
        }
        if bytes.contains(&0) {
            record_unverified(hit.path.as_str(), "binary");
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
        match current {
            Ok((current, incomplete)) => {
                *truncated |= incomplete;
                replacements.insert(hit.path.as_str(), current);
            }
            Err(error) if current_search_timed_out(&error) => {
                return Err(error.with_coded_context(|| {
                    coded!(TimedOut, "current-source recheck interrupted")
                        .with_detail(tp_core::coded_error::CodeDetail::CurrentSourceRecheck)
                }));
            }
            Err(_) => {
                record_unverified(hit.path.as_str(), "unextractable");
            }
        }
    }
    let unsearched = unverified.len();
    if unsearched > 0 {
        *truncated = true;
        coverage["current_source_unsearched"] = unsearched.into();
        coverage["current_source_recheck"] =
            serde_json::json!({"status":"incomplete", "unsearched_paths":unsearched});
        if !unverified_sample.is_empty() {
            coverage["unsearched_paths"] = unverified_sample.into();
        }
    }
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
    let mut replacements: HashMap<String, Vec<Hit>> = replacements
        .into_iter()
        .map(|(path, current)| (path.to_owned(), current))
        .collect();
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
    let mut unverified: HashSet<String> = HashSet::new();
    let mut unverified_sample: Vec<String> = Vec::new();
    let mut record_unverified = |path: &str, reason: &'static str| {
        if unverified.insert(path.to_owned()) && unverified_sample.len() < UNSEARCHED_PATH_SAMPLE {
            unverified_sample.push(format!("{path} ({reason})"));
        }
    };
    let mut reextracted = 0;
    for hit in hits.iter() {
        if deadline.expired() {
            anyhow::bail!(
                coded!(TimedOut, "current-source recheck deadline expired")
                    .with_detail(tp_core::coded_error::CodeDetail::CurrentSourceRecheck)
            );
        }
        let Some(revision) = hit.revision.as_deref() else {
            continue;
        };
        if !checked.insert(hit.path.as_str()) {
            continue;
        }
        if checked.len() > MAX_CHECKED_FILES {
            record_unverified(hit.path.as_str(), "check_cap");
            continue;
        }
        let read = decode_path(&hit.path)
            .and_then(|path| source::read_contained(&store.root, &path, source::MAX_READ_BYTES));
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(error) if missing(&error) => {
                replacements.insert(hit.path.clone(), Vec::new());
                continue;
            }
            Err(error) if ErrorCode::SourceExcluded.is_code_of(&error) => {
                record_unverified(hit.path.as_str(), "oversized");
                continue;
            }
            Err(_) => {
                record_unverified(hit.path.as_str(), "read_error");
                continue;
            }
        };
        if ContentRevision::of(&bytes).to_string() == revision {
            continue;
        }
        if bytes.contains(&0) {
            record_unverified(hit.path.as_str(), "binary");
            continue;
        }
        if let Some(prefilter) = prefilter.as_mut()
            && !prefilter.admits(&hit.path, &bytes)
        {
            replacements.insert(hit.path.clone(), Vec::new());
            continue;
        }
        if cross_file {
            record_unverified(hit.path.as_str(), "cross_file_refs");
            continue;
        }
        if reextracted == MAX_REEXTRACTED_FILES {
            record_unverified(hit.path.as_str(), "recheck_cap");
            continue;
        }
        reextracted += 1;
        let current = source::usable_extraction(&hit.path, tp_extract::extract(&hit.path, &bytes))
            .and_then(|extraction| {
                current_refs(store, query, &hit.path, &bytes, &extraction, deadline)
            });
        match current {
            Ok((current, incomplete)) => {
                *truncated |= incomplete;
                replacements.insert(hit.path.clone(), current);
            }
            Err(error) if current_search_timed_out(&error) => {
                return Err(error.with_coded_context(|| {
                    coded!(TimedOut, "current-source recheck interrupted")
                        .with_detail(tp_core::coded_error::CodeDetail::CurrentSourceRecheck)
                }));
            }
            Err(_) => {
                record_unverified(hit.path.as_str(), "unextractable");
            }
        }
    }
    let unsearched = unverified.len();
    if unsearched > 0 {
        *truncated = true;
        coverage["current_source_unsearched"] = unsearched.into();
        coverage["current_source_recheck"] =
            serde_json::json!({"status":"incomplete", "unsearched_paths":unsearched});
        if !unverified_sample.is_empty() {
            coverage["unsearched_paths"] = unverified_sample.into();
        }
    }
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
    Ok(())
}

/// A `timed_out` code in any layer: context may wrap the interrupted search.
fn current_search_timed_out(error: &anyhow::Error) -> bool {
    tp_core::coded_error::ErrorCode::TimedOut.is_anywhere_in(error)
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
