//! Worktree-current answers where a parent index is behind: definitions and file
//! maps re-extracted from the worktree's bytes, never written to any index. A
//! file is changed when Git divergence lists it or its bytes no longer hash to
//! the indexed revision ([`WorktreeHashes`]).
use super::{ParentFallback, WorktreeDivergence, hit_verification::WorktreeHashes};
use anyhow::Result;
use rusqlite::OptionalExtension;
use std::collections::HashSet;
use tp_extract::Definition;
use tp_index::{
    results::{Hit, ResultSet},
    search::{
        BoundPathFilter, FinalRerank, InvocationDirectory, Query, RerankScorer,
        telemetry::RetrievalTrace,
    },
    source,
    store::Store,
};
use tp_kernel::{identity::ContentRevision, path_codec::decode_path};
use tp_runtime::query_deadline::QueryDeadline;

#[cfg(test)]
mod tests;
mod worktree_refs;

/// Most changed files re-evaluated for one search query.
const MAX_RECHECKED_FILES: usize = 64;
/// Most divergent files prefiltered against query literals before extraction.
const MAX_PREFILTERED_FILES: usize = 4_096;
/// Most bytes read by the divergent-file literal prefilter.
const MAX_PREFILTER_BYTES: usize = 128 * 1024 * 1024;
/// Most unsearched paths sampled into coverage responses.
const UNSEARCHED_PATH_SAMPLE: usize = 5;

/// Plain text and `sym:` queries can return stale indexed source candidates.
fn rechecks_search_query(query: &Query) -> bool {
    query.is_exact() || (!query.is_regex() && !query.text.is_empty())
}

/// Whether a command invokes `refs` (either `refs ...` or `search refs:...`).
fn is_refs_request(verb: &str, words: &[String]) -> bool {
    verb == "refs"
        || (verb == "search" && words.get(1).is_some_and(|word| word.starts_with("refs:")))
}

/// Tracks unsearched worktree paths without double-counting and keeps a bounded sample.
struct UnsearchedTracker {
    paths: HashSet<String>,
    sample: Vec<String>,
    count: usize,
    incomplete: bool,
    exact: bool,
}

impl UnsearchedTracker {
    fn new(divergence_complete: bool) -> Self {
        Self {
            paths: HashSet::new(),
            sample: Vec::new(),
            count: 0,
            incomplete: !divergence_complete,
            exact: divergence_complete,
        }
    }

    fn record(&mut self, path: &str, reason: &str) {
        if self.paths.insert(path.to_owned()) {
            self.count += 1;
            self.incomplete = true;
            self.push_sample(path, reason);
        }
    }

    fn record_unknown(&mut self, path: &str, reason: &str) {
        self.incomplete = true;
        self.exact = false;
        self.push_sample(path, reason);
    }

    fn push_sample(&mut self, path: &str, reason: &str) {
        if self.sample.len() < UNSEARCHED_PATH_SAMPLE {
            let label = format!("{path} ({reason})");
            if !self.sample.contains(&label) {
                self.sample.push(label);
            }
        }
    }
}

/// Typed outcome of reading one worktree file for prefiltering or extraction.
pub(super) enum WorktreeBytes {
    Text(Vec<u8>),
    Missing,
    Binary,
    Oversized,
    ReadError,
}

/// Reads current worktree bytes (or reuses prefetched text bytes) without string error matching.
pub(super) fn read_worktree_bytes(
    root: &std::path::Path,
    path: &str,
    prefetched: Option<Vec<u8>>,
) -> WorktreeBytes {
    if let Some(bytes) = prefetched {
        return WorktreeBytes::Text(bytes);
    }
    let read = decode_path(path)
        .map_err(tp_index::IndexError::from)
        .and_then(|relative| source::read_contained(root, &relative, source::MAX_READ_BYTES));
    match read {
        Ok(bytes) if bytes.contains(&0) => WorktreeBytes::Binary,
        Ok(bytes) => WorktreeBytes::Text(bytes),
        Err(error) if path_missing(&error) => WorktreeBytes::Missing,
        Err(error) if tp_kernel::coded_error::ErrorCode::SourceExcluded.matches(&error) => {
            WorktreeBytes::Oversized
        }
        Err(_) => WorktreeBytes::ReadError,
    }
}

/// A parent search answer brought up to the worktree.
pub(super) struct WorktreeSymbols {
    /// Current-source matches mixed with unchanged parent candidates.
    pub hits: Vec<Hit>,
    /// Every changed file found: rechecked, gone, or unextractable (whose
    /// parent hits stay, unverified).
    pub changed: HashSet<String>,
    /// False only when every changed path and parent candidate was examined.
    pub incomplete: bool,
    /// Count of known paths that could not be re-extracted; the count is a
    /// lower bound when discovery or hashing was incomplete.
    pub unsearched_paths: usize,
    pub unsearched_paths_exact: bool,
    /// Bounded sample of unsearched paths formatted `PATH (REASON)`.
    pub unsearched_sample: Vec<String>,
    /// At least one current-file retrieval lane reached its candidate limit.
    pub truncated: bool,
}

/// The opt-in rerank of a standalone parent-index search, run after the
/// worktree recheck so a replaced hit, whose revision has no indexed body in
/// the parent, stays unscored ([`FinalRerank`]).
pub(crate) struct ParentRerank<'a> {
    pub scorer: &'a dyn RerankScorer,
    pub trace: &'a mut RetrievalTrace,
}

impl ParentRerank<'_> {
    fn run(self, store: &Store, query: &Query, found: &mut ResultSet, deadline: &QueryDeadline) {
        let rerank = FinalRerank {
            query,
            cache: store.index_cache(),
            scorer: self.scorer,
            deadline,
        };
        let (outcome, _) = rerank.run(
            &mut found.hits,
            |hit| Some(hit),
            |_| Some(store),
            self.trace,
        );
        outcome.record(&mut found.coverage);
    }
}

/// Worktree bytes exist but their definitions cannot be known.
pub(super) fn unextractable(error: &anyhow::Error) -> bool {
    is_unextractable_code(crate::cli_errors::error_code(error))
}

pub(super) fn is_unextractable_code(code: Option<tp_kernel::coded_error::ErrorCode>) -> bool {
    use tp_kernel::coded_error::ErrorCode;
    matches!(
        code,
        Some(ErrorCode::SourceExcluded | ErrorCode::ExtractionUnavailable)
    )
}

impl ParentFallback {
    /// Completes a parent-index answer from worktree bytes: searches recheck
    /// changed files, then run `rerank` if given; `map` of a changed file
    /// re-extracts it. Returns the changed files it found, for the answer's
    /// differing count.
    pub(crate) fn complete_answer(
        &mut self,
        store: &Store,
        request: &(&str, &[String], &Query, &InvocationDirectory),
        found: &mut ResultSet,
        hashes: &mut WorktreeHashes,
        rerank: Option<ParentRerank<'_>>,
        deadline: &QueryDeadline,
    ) -> Result<HashSet<String>> {
        check_deadline(deadline)?;
        let &(verb, words, query, origin) = request;
        if verb == "map" {
            let Some(target) = words.get(1) else {
                return Ok(HashSet::new());
            };
            let filter = tp_index::search::PathFilter::prefix(target);
            let Some(path) = filter
                .resolve_single_file(&store.conn)?
                .or_else(|| filter.includes().first().cloned())
            else {
                return Ok(HashSet::new());
            };
            let git_changed = self.divergence.contains(&path);
            let mut bytes_changed =
                Self::refresh_current_map_with_hashes(store, &path, found, hashes)?;
            if git_changed && !bytes_changed {
                Self::replace_map_from_current_source(store, &path, found);
            } else if !git_changed && !bytes_changed {
                bytes_changed = Self::outline_unindexed_file(store, &filter, found);
            }
            if git_changed || bytes_changed {
                check_deadline(deadline)?;
                return Ok(HashSet::from([path.clone()]));
            }
        } else if is_refs_request(verb, words) {
            let text = words.get(1..).unwrap_or_default().join(" ");
            let ref_query = tp_index::search::reference_query(&text)?;
            let parent = std::mem::take(&mut found.hits);
            let symbols = self.worktree_refs(store, &ref_query, parent, hashes, deadline)?;
            found.hits = symbols.hits;
            found.truncated |= symbols.truncated;
            tp_index::search::update_reference_counts(&found.hits, &mut found.coverage);
            if symbols.incomplete {
                found.truncated = true;
                found.coverage["worktree_reextraction"] = serde_json::json!({
                    "status": "incomplete",
                    "unsearched_paths": symbols.unsearched_paths,
                    "unsearched_paths_exact": symbols.unsearched_paths_exact,
                });
                if !symbols.unsearched_sample.is_empty() {
                    found.coverage["unsearched_paths"] = symbols.unsearched_sample.into();
                }
            }
            return Ok(symbols.changed);
        } else if verb == "search" && rechecks_search_query(query) {
            let parent = std::mem::take(&mut found.hits);
            let symbols = self.worktree_symbols(store, query, parent, origin, hashes, deadline)?;
            found.hits = symbols.hits;
            found.truncated |= symbols.truncated;
            if let Some(rerank) = rerank {
                rerank.run(store, query, found, deadline);
            }
            if symbols.incomplete {
                found.truncated = true;
                found.coverage["worktree_reextraction"] = serde_json::json!({
                    "status": "incomplete",
                    "unsearched_paths": symbols.unsearched_paths,
                    "unsearched_paths_exact": symbols.unsearched_paths_exact,
                });
                if !symbols.unsearched_sample.is_empty() {
                    found.coverage["unsearched_paths"] = symbols.unsearched_sample.into();
                }
            }
            if !symbols.changed.is_empty()
                && matches!(
                    found.coverage["semantic_status"].as_str(),
                    Some("ready" | "partial")
                )
            {
                found.coverage["worktree_semantic"] = serde_json::json!({
                    "status": "unverified",
                    "files": symbols.changed.len(),
                });
                found.coverage["semantic_status"] = "partial".into();
            }
            return Ok(symbols.changed);
        }
        Ok(HashSet::new())
    }

    /// Replaces an exact-file outline when its current bytes differ from the
    /// indexed revision, including a readable worktree index published before
    /// a later commit, and outlines a current file the index does not list yet.
    pub(crate) fn refresh_current_map(
        store: &Store,
        target: &str,
        found: &mut ResultSet,
    ) -> Result<bool> {
        let filter = tp_index::search::PathFilter::prefix(target);
        let Some(path) = filter.resolve_single_file(&store.conn)? else {
            return Ok(Self::outline_unindexed_file(store, &filter, found));
        };
        let mut hashes = WorktreeHashes::default();
        Self::refresh_current_map_with_hashes(store, &path, found, &mut hashes)
    }

    /// Answers a `no_indexed_path` miss from the current file it names, when the
    /// published index lags that file (an unfinished reconcile, or a parent index
    /// that predates it). A missing, binary, or unextractable path keeps the miss.
    fn outline_unindexed_file(
        store: &Store,
        filter: &tp_index::search::PathFilter,
        found: &mut ResultSet,
    ) -> bool {
        if found.coverage.get("no_indexed_path").is_none() {
            return false;
        }
        let Some(path) = filter.includes().first() else {
            return false;
        };
        let Some(hits) = reextracted_map(store, path) else {
            return false;
        };
        found.hits = hits;
        if let Some(coverage) = found.coverage.as_object_mut() {
            coverage.remove("no_indexed_path");
        }
        found.coverage["worktree_map"] = serde_json::json!({
            "status": "unindexed_current_file",
            "path": path,
        });
        true
    }

    /// Retains indexed hits only when current bytes verify their revision.
    pub(crate) fn refresh_current_map_with_hashes(
        store: &Store,
        path: &str,
        found: &mut ResultSet,
        hashes: &mut WorktreeHashes,
    ) -> Result<bool> {
        let revision: Option<String> = store
            .conn
            .query_row("SELECT revision FROM files WHERE path=?1", [path], |row| {
                row.get(0)
            })
            .optional()?;
        let Some(revision) = revision else {
            if found.hits.iter().any(|hit| hit.path.as_ref() == path) {
                Self::mark_map_unavailable(found, path, "indexed map revision could not be read");
                return Ok(true);
            }
            return Ok(false);
        };
        match hashes.check(&store.root, path, Some(&revision)) {
            Some(true) => Ok(false),
            Some(false) => {
                Self::replace_map_from_current_source(store, path, found);
                Ok(true)
            }
            None => {
                Self::mark_map_unavailable(found, path, "current source could not be verified");
                Ok(true)
            }
        }
    }

    fn replace_map_from_current_source(store: &Store, path: &str, found: &mut ResultSet) {
        if let Some(hits) = reextracted_map(store, path) {
            found.hits = hits;
            if let Some(coverage) = found.coverage.as_object_mut() {
                coverage.remove("no_indexed_path");
            }
            found.coverage["worktree_map"] = serde_json::json!({
                "status": "reextracted",
                "path": path,
            });
        } else {
            Self::mark_map_unavailable(found, path, "changed source could not be outlined");
        }
    }

    fn mark_map_unavailable(found: &mut ResultSet, path: &str, reason: &str) {
        found.hits.clear();
        found.truncated = true;
        found.coverage["worktree_map"] = serde_json::json!({
            "status": "unavailable",
            "path": path,
            "reason": reason,
        });
    }

    /// Replaces `parent` hits in changed files with candidates those files hold
    /// now. At most [`MAX_RECHECKED_FILES`] files are rechecked, divergent files first,
    /// then parent-hit files in rank order while the hash budget lasts.
    #[expect(
        clippy::too_many_lines,
        reason = "single worktree symbol recheck and candidate replacement pass"
    )]
    pub(super) fn worktree_symbols(
        &mut self,
        store: &Store,
        query: &Query,
        parent: Vec<Hit>,
        origin: &InvocationDirectory,
        hashes: &mut WorktreeHashes,
        deadline: &QueryDeadline,
    ) -> Result<WorktreeSymbols> {
        check_deadline(deadline)?;
        let root = &store.root;
        // A cached Git diff cannot see an edit or new file made since it was
        // recorded. Search misses have no parent hit whose revision can reveal
        // a recent addition, so refresh discovery on that path.
        if rechecks_search_query(query) && parent.is_empty() {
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
        // Re-extraction stops early enough to leave a quarter of the remaining
        // deadline for the answer; unchecked files keep their parent hits, unverified.
        let remaining = deadline.remaining();
        let recheck_deadline = deadline.capped(remaining.saturating_sub(remaining / 4));
        let mut prefilter = tp_index::search::LiteralPrefilter::for_search(query);
        let mut changed: Vec<(String, Option<Vec<u8>>)> =
            Vec::with_capacity(divergent.len().min(MAX_RECHECKED_FILES));
        let mut selected: HashSet<String> =
            HashSet::with_capacity(divergent.len().min(MAX_RECHECKED_FILES));
        let mut replaced = HashSet::new();
        let mut unextractable_paths = HashSet::new();
        let mut unsearched = UnsearchedTracker::new(self.divergence.complete);
        if let Some(prefilter) = prefilter.as_mut() {
            let mut scanned_files = 0usize;
            let mut scanned_bytes = 0usize;
            for (index, &path) in divergent.iter().enumerate() {
                if recheck_deadline.expired() {
                    for &rest in &divergent[index..] {
                        unsearched.record(rest, "deadline");
                    }
                    break;
                }
                if scanned_files == MAX_PREFILTERED_FILES {
                    for &rest in &divergent[index..] {
                        unsearched.record(rest, "prefilter_file_cap");
                    }
                    break;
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
                    Err(error)
                        if tp_kernel::coded_error::ErrorCode::SourceExcluded.matches(&error) =>
                    {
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
                if !prefilter.admits(path, &bytes) {
                    replaced.insert(path.to_owned());
                    continue;
                }
                if changed.len() < MAX_RECHECKED_FILES {
                    selected.insert(path.to_owned());
                    changed.push((path.to_owned(), Some(bytes)));
                } else {
                    unsearched.record(path, "recheck_cap");
                }
            }
        } else {
            for &path in &divergent {
                if changed.len() < MAX_RECHECKED_FILES {
                    selected.insert(path.to_owned());
                    changed.push((path.to_owned(), None));
                } else {
                    unsearched.record(path, "recheck_cap");
                }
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
                Some(false) if changed.len() < MAX_RECHECKED_FILES => {
                    selected.insert(hit_path.to_owned());
                    changed.push((hit_path.to_owned(), None));
                }
                Some(false) => {
                    unsearched.record(hit_path, "recheck_cap");
                }
                Some(true) => {}
                None => {
                    unsearched.record_unknown(hit_path, "hash_cap");
                    break;
                }
            }
        }
        let changed_order: Vec<String> = changed.iter().map(|(path, _)| path.clone()).collect();
        let mut current_by_path = std::collections::HashMap::with_capacity(changed.len());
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
            match current_file_hits(store, &path, &bytes, query, &parent, &recheck_deadline) {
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
        for path in changed_order {
            if replaced.contains(&path) && emitted.insert(path.clone()) {
                hits.extend(current_by_path.remove(&path).unwrap_or_default());
            }
        }
        if query.is_exact() {
            tp_index::search::rank_definitions(&mut hits, origin);
        }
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

/// Whether a failed read means that the path no longer exists.
fn path_missing(error: &tp_index::IndexError) -> bool {
    error.has_io_error_kind(|kind| kind == std::io::ErrorKind::NotFound)
}

/// Re-runs normal search lanes against one changed file's worktree bytes.
fn current_file_hits(
    store: &Store,
    path: &str,
    bytes: &[u8],
    query: &Query,
    parent: &[Hit],
    deadline: &QueryDeadline,
) -> Result<(Vec<Hit>, bool)> {
    check_deadline(deadline)?;
    let extraction = source::usable_extraction(path, tp_extract::extract(path, bytes))?;
    check_deadline(deadline)?;
    let (mut hits, truncated) =
        tp_index::search::search_current_file(store, query, path, bytes, &extraction, deadline)?;
    let semantic = parent
        .iter()
        .any(|hit| hit.path.as_ref() == path && hit.provenance() == Some("semantic"));
    if semantic
        && let Some(hit) =
            tp_index::search::semantic_representative(query, path, bytes, &extraction)
    {
        hits.push(hit);
    }
    for hit in &mut hits {
        if let Some(provenance) = hit.provenance() {
            let updated = format!("worktree_current:{provenance}");
            hit.set_provenance(Some(updated));
        }
    }
    Ok((hits, truncated))
}

fn check_deadline(deadline: &QueryDeadline) -> Result<()> {
    if deadline.expired() {
        anyhow::bail!(coded!(TimedOut, "worktree re-extraction deadline expired"));
    }
    Ok(())
}

/// Types and members of a changed file, extracted from its worktree bytes;
/// `None` keeps the parent's rows when the file cannot be extracted.
fn reextracted_map(store: &Store, path: &str) -> Option<Vec<Hit>> {
    let bytes = source::read_contained(
        &store.root,
        &decode_path(path).ok()?,
        source::MAX_READ_BYTES,
    )
    .ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let revision = ContentRevision::of(&bytes).to_string();
    let extraction = source::usable_extraction(path, tp_extract::extract(path, &bytes));
    let mut definitions = extraction.ok()?.definitions;
    tp_index::search::outline_extracted(&mut definitions);
    Some(
        definitions
            .into_iter()
            .map(|definition| definition_hit(path, &bytes, &revision, definition))
            .collect(),
    )
}

fn definition_hit(path: &str, bytes: &[u8], revision: &str, definition: Definition) -> Hit {
    let (start_line, end_line) =
        source::line_span(bytes, definition.start_usize(), definition.end_usize());
    Hit::new(
        path,
        definition.start_usize(),
        definition.end_usize(),
        start_line,
        end_line,
        definition.name,
        definition.kind.as_str(),
    )
    .with_revision(Some(revision))
    .with_container(definition.container)
    .with_provenance(Some("reextracted"))
}

/// Filters a changed path as the query's `file:` (bound once) and `lang:` words would.
fn query_admits_path(query: &Query, paths: Option<&BoundPathFilter>, path: &str) -> bool {
    paths.is_none_or(|paths| paths.matches(path))
        && (query.language.is_empty() || tp_extract::language(path) == query.language)
}
