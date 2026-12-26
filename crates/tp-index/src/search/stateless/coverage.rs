//! Cache-free coverage: what the bounded walk and reads searched, why they
//! stopped early, and a narrower subject for the CLI to scope and quote.
use crate::{
    results::{MAX_HITS, ResultSet},
    search::{Query, QueryMode, RetrievalLanes},
};
use serde_json::{Value, json};

/// Why a scan stopped before searching every eligible file.
pub(super) const LIMIT_DEADLINE: &str = "deadline";
pub(super) const LIMIT_FILES: &str = "file_cap";
pub(super) const LIMIT_BYTES: &str = "byte_cap";
pub(super) const LIMIT_FACTS: &str = "fact_cap";
pub(super) const LIMIT_WALK: &str = "walk_cap";
pub(super) const LIMIT_BODIES_SKIPPED: &str = "path_matches_first";
pub(super) const LIMIT_HITS: &str = "hit_cap";
pub(super) const LIMIT_SOURCE_FAILURES: &str = "source_failures";
pub(super) const LIMIT_OVERSIZED: &str = "oversized";
pub(super) const LIMIT_PARSE_FAILURE: &str = "parse_failure";
/// Most unsearched paths sampled into coverage responses.
pub(super) const UNSEARCHED_PATH_SAMPLE: usize = 5;

/// Precision of `CurrentCoverage::unsearched_files`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum UnsearchedPrecision {
    #[default]
    Exact,
    LowerBound,
    Unknown,
}

#[derive(Clone, Debug)]
pub(super) struct CurrentCoverage {
    pub walked_files: usize,
    pub read_files: usize,
    /// Files read and ruled out by the literal prefilter without extraction.
    pub prefiltered_files: usize,
    pub excluded_files: usize,
    /// Oversized text files that could not be prefiltered out or extracted.
    pub oversized_unsearched: usize,
    pub read_failures: usize,
    pub walk_failures: usize,
    pub parse_failures: usize,
    pub unsearched_files: usize,
    pub unsearched_precision: UnsearchedPrecision,
    pub path_catalog_truncated: bool,
    pub prefilter_bytes: usize,
    pub bytes_read: usize,
    pub facts_indexed: usize,
    pub complete: bool,
    /// The first limit that stopped the scan, if any.
    pub limit: Option<&'static str>,
    /// `kind:file` body lane: `complete`, `partial`, or `skipped`.
    pub body_lane: Option<&'static str>,
    /// The first eligible path left unsearched, which scopes the follow-up.
    pub first_unsearched: Option<String>,
    /// Bounded sample of unsearched paths formatted `PATH (REASON)`.
    pub unsearched_paths: Vec<String>,
    /// Bounded sample of paths whose parse failed (unsearched for structural queries).
    pub parse_failure_paths: Vec<String>,
}

impl Default for CurrentCoverage {
    fn default() -> Self {
        Self {
            walked_files: 0,
            read_files: 0,
            prefiltered_files: 0,
            excluded_files: 0,
            oversized_unsearched: 0,
            read_failures: 0,
            walk_failures: 0,
            parse_failures: 0,
            unsearched_files: 0,
            unsearched_precision: UnsearchedPrecision::Exact,
            path_catalog_truncated: false,
            prefilter_bytes: 0,
            bytes_read: 0,
            facts_indexed: 0,
            complete: true,
            limit: None,
            body_lane: None,
            first_unsearched: None,
            unsearched_paths: Vec::new(),
            parse_failure_paths: Vec::new(),
        }
    }
}

impl CurrentCoverage {
    pub(super) fn mark_unsearched_lower_bound(&mut self) {
        if self.unsearched_precision == UnsearchedPrecision::Exact {
            self.unsearched_precision = UnsearchedPrecision::LowerBound;
        }
    }

    pub(super) fn mark_unsearched_unknown(&mut self) {
        self.unsearched_precision = UnsearchedPrecision::Unknown;
    }

    pub(super) const fn unsearched_lower_bound(&self) -> bool {
        matches!(self.unsearched_precision, UnsearchedPrecision::LowerBound)
    }

    pub(super) const fn unsearched_unknown(&self) -> bool {
        matches!(self.unsearched_precision, UnsearchedPrecision::Unknown)
    }
    /// Records one unsearched path and reason, bounded to [`UNSEARCHED_PATH_SAMPLE`].
    pub(super) fn record_unsearched_path(&mut self, path: &str, reason: &str) {
        if self.unsearched_paths.len() >= UNSEARCHED_PATH_SAMPLE {
            return;
        }
        let label = format!("{path} ({reason})");
        if !self.unsearched_paths.contains(&label) {
            self.unsearched_paths.push(label);
        }
    }

    /// Records a parse failure; structural queries treat these paths as unsearched.
    pub(super) fn record_parse_failure(&mut self, path: &str) {
        self.parse_failures = self.parse_failures.saturating_add(1);
        if self.parse_failure_paths.len() < UNSEARCHED_PATH_SAMPLE
            && !self.parse_failure_paths.iter().any(|known| known == path)
        {
            self.parse_failure_paths.push(path.to_owned());
        }
    }

    /// Records that `unsearched` eligible files, starting at `first`, were not searched.
    pub(super) fn stop(&mut self, limit: &'static str, unsearched: usize, first: Option<&str>) {
        self.complete = false;
        self.unsearched_files = self.unsearched_files.saturating_add(unsearched);
        self.limit.get_or_insert(limit);
        if self.first_unsearched.is_none() {
            self.first_unsearched = first.map(str::to_owned);
        }
        if let Some(path) = first {
            self.record_unsearched_path(path, limit);
        }
    }

    /// Records a stop along with up to [`UNSEARCHED_PATH_SAMPLE`] remaining paths.
    pub(super) fn stop_with_paths<S: AsRef<str>>(
        &mut self,
        limit: &'static str,
        unsearched: usize,
        remaining: &[S],
    ) {
        self.stop(limit, unsearched, remaining.first().map(AsRef::as_ref));
        for path in remaining.iter().take(UNSEARCHED_PATH_SAMPLE) {
            self.record_unsearched_path(path.as_ref(), limit);
        }
    }

    pub(super) fn value(
        &self,
        complete: bool,
        limit: Option<&'static str>,
        unsearched_paths: &[String],
    ) -> Value {
        let mut value = json!({
            "mode": "stateless",
            "complete": complete,
            "walked_files": self.walked_files,
            "read_files": self.read_files,
            "prefiltered_files": self.prefiltered_files,
            "excluded_files": self.excluded_files,
            "read_failures": self.read_failures,
            "walk_failures": self.walk_failures,
            "parse_failures": self.parse_failures,
            "unsearched_files": self.unsearched_files,
            "unsearched_lower_bound": self.unsearched_lower_bound(),
            "unsearched_unknown": self.unsearched_unknown(),
            "path_catalog_truncated": self.path_catalog_truncated,
            "prefilter_bytes": self.prefilter_bytes,
            "bytes_read": self.bytes_read,
            "facts_indexed": self.facts_indexed,
        });
        if let Some(limit) = limit {
            value["limit"] = limit.into();
        }
        if let Some(lane) = self.body_lane {
            value["body_lane"] = lane.into();
        }
        if !unsearched_paths.is_empty() {
            value["unsearched_paths"] = unsearched_paths.into();
        }
        value
    }
}

/// The command an incomplete page suggests next.
#[derive(Clone, Copy)]
pub(super) enum FollowUp<'a> {
    Search(&'a Query),
    Refs(&'a Query),
    Map,
}

impl FollowUp<'_> {
    /// Structural queries depend on complete parsing; lexical text searches do not.
    fn requires_parsed_syntax(self) -> bool {
        match self {
            Self::Refs(_) | Self::Map => true,
            Self::Search(query) => {
                query.is_exact() || (!query.kind.is_empty() && query.kind != "file")
            }
        }
    }
}

pub(super) fn apply(
    set: &mut ResultSet,
    current: &CurrentCoverage,
    follow_up: FollowUp<'_>,
    lanes: RetrievalLanes,
) {
    let structural = follow_up.requires_parsed_syntax();
    let parse_unsearched = if structural {
        current.parse_failures
    } else {
        0
    };
    let unsearched = current
        .unsearched_files
        .saturating_add(current.read_failures)
        .saturating_add(current.walk_failures)
        .saturating_add(current.oversized_unsearched)
        .saturating_add(parse_unsearched);
    let mut unsearched_paths = current.unsearched_paths.clone();
    if structural && current.parse_failures > 0 {
        for path in &current.parse_failure_paths {
            if unsearched_paths.len() >= UNSEARCHED_PATH_SAMPLE {
                break;
            }
            let label = format!("{path} ({LIMIT_PARSE_FAILURE})");
            if !unsearched_paths.contains(&label) {
                unsearched_paths.push(label);
            }
        }
    }
    let effective_limit = current
        .limit
        .or_else(|| (structural && current.parse_failures > 0).then_some(LIMIT_PARSE_FAILURE))
        .or_else(|| (current.oversized_unsearched > 0).then_some(LIMIT_OVERSIZED));
    let complete = current.complete
        && unsearched == 0
        && !current.unsearched_unknown()
        && !current.path_catalog_truncated
        && !(set.truncated && set.hits.is_empty());
    set.generation = 0;
    set.coverage["endpoint"] = "stateless_current_source".into();
    set.coverage["complete"] = complete.into();
    set.coverage["indexed_files"] = current.read_files.into();
    set.coverage["total_files"] = current.walked_files.into();
    set.coverage["indexed_bytes"] = current.bytes_read.into();
    set.coverage["excluded_files"] = current.excluded_files.into();
    set.coverage["walk_failures"] = current.walk_failures.into();
    set.coverage["parse_failures"] = current.parse_failures.into();
    set.coverage["current_source"] = current.value(complete, effective_limit, &unsearched_paths);
    if unsearched > 0 {
        set.coverage["current_source_unsearched"] = unsearched.into();
    }
    if !unsearched_paths.is_empty() {
        set.coverage["unsearched_paths"] = unsearched_paths.into();
    }
    if set.hits.is_empty() {
        if !complete && let Some(coverage) = set.coverage.as_object_mut() {
            coverage.remove("filter_diagnosis");
        }
        set.coverage["absence"] = if complete { "exhaustive" } else { "not_proven" }.into();
    }
    set.truncated |= !complete || current.path_catalog_truncated;
    if let Some((hint, next)) = follow_up_hint(current, effective_limit, follow_up) {
        set.coverage["hint"] = hint.into();
        if let Some(next) = next {
            set.coverage["follow_up_subject"] = next.into();
        }
    }
    let query = match follow_up {
        FollowUp::Search(query) => Some(query),
        FollowUp::Refs(_) | FollowUp::Map => None,
    };
    let eligible = query.is_some_and(Query::semantic_eligible);
    let status = if eligible { "unavailable" } else { "skipped" };
    if lanes.semantic() {
        set.coverage["semantic_status"] = status.into();
        set.coverage["semantic_reason"] = "stateless current-source mode".into();
    }
    if lanes.rerank() {
        set.coverage["rerank_status"] = status.into();
        set.coverage["rerank_reason"] = "stateless current-source mode".into();
    }
}

/// A one-line explanation of a scan limit, plus a narrower subject when the
/// first unsearched path names a directory.
fn follow_up_hint(
    current: &CurrentCoverage,
    limit: Option<&'static str>,
    follow_up: FollowUp<'_>,
) -> Option<(String, Option<String>)> {
    let limit = limit?;
    let searched = current.read_files.saturating_add(current.prefiltered_files);
    let unsearched = if current.unsearched_lower_bound() {
        format!("{}+", current.unsearched_files)
    } else {
        current.unsearched_files.to_string()
    };
    let hint = match (limit, follow_up) {
        (LIMIT_HITS, _) => {
            format!("{limit}: live regex reached the {MAX_HITS}-hit cap; narrow with file:PREFIX")
        }
        (LIMIT_SOURCE_FAILURES, _) => {
            let failed = current.read_failures.saturating_add(current.walk_failures);
            format!(
                "{limit}: {failed} source reads or walk entries failed; narrow with file:PREFIX"
            )
        }
        (LIMIT_OVERSIZED, _) => format!(
            "{limit}: {} oversized text file(s) exceeded the extraction byte cap",
            current.oversized_unsearched
        ),
        (LIMIT_PARSE_FAILURE, _) => format!(
            "{limit}: {} file(s) failed syntax parsing; lexical or re: search still inspects raw text",
            current.parse_failures
        ),
        (LIMIT_BODIES_SKIPPED, _) => {
            "path matches filled the page, so file bodies were not searched; \
             use re:TEXT or drop kind:file for body matches"
                .to_owned()
        }
        (_, FollowUp::Map) => format!(
            "{limit}: outlined {} files, {unsearched} not outlined; map a subdirectory",
            current.read_files
        ),
        _ if current.path_catalog_truncated => format!(
            "{limit}: the file catalog stopped early; retry, or search from a narrower --root"
        ),
        _ => format!(
            "{limit}: searched {searched} files, {unsearched} unsearched; narrow with file:PREFIX"
        ),
    };
    let parent = current
        .first_unsearched
        .as_deref()
        .and_then(|path| path.rsplit_once('/'))
        .map(|(directory, _)| directory);
    let next = parent.and_then(|parent| match follow_up {
        FollowUp::Map => Some(parent.to_owned()),
        _ if current.path_catalog_truncated => None,
        FollowUp::Search(query) | FollowUp::Refs(query) => {
            let scope = narrower_scope(parent, query);
            // A literal wildcard in a directory would turn the filter into a glob.
            // Only replace an include filter with a more specific directory.
            let includes = query.path.includes();
            let narrower = includes.is_empty()
                || includes.iter().any(|path| {
                    scope
                        .strip_prefix(path.trim_end_matches('/'))
                        .is_some_and(|tail| tail.starts_with('/'))
                });
            (narrower && !scope.contains(['*', '?'])).then(|| scoped_query(query, scope))
        }
    });
    Some((hint, next))
}

/// A complete miss still owns its matching paths even when the literal
/// prefilter ruled all of them out before extraction.
pub(super) fn mark_matched_paths(
    set: &mut ResultSet,
    query: &Query,
    store: &crate::store::Store,
) -> crate::index_error::Result<()> {
    if set.hits.is_empty()
        && set.coverage["complete"] == true
        && query.path.includes_indexed_path(&store.conn)?
    {
        set.coverage["matched_file_filter"] = true.into();
    }
    Ok(())
}

/// `parent` cut one component below the query's deepest `file:` value (two
/// components without one), so the follow-up narrows the original scope.
fn narrower_scope<'a>(parent: &'a str, query: &Query) -> &'a str {
    let depth = query
        .path
        .includes()
        .iter()
        .map(|value| value.trim_matches('/').split('/').count() + 1)
        .max()
        .unwrap_or(2);
    match parent.match_indices('/').nth(depth.saturating_sub(1)) {
        Some((cut, _)) => &parent[..cut],
        None => parent,
    }
}

/// `query` rewritten with its `file:` values replaced by `directory/`.
fn scoped_query(query: &Query, directory: &str) -> String {
    let mut words = Vec::with_capacity(4 + query.path.excludes().len());
    let prefix = match query.mode {
        QueryMode::ExactSymbol => "sym:",
        QueryMode::Regex => "re:",
        QueryMode::FreeText => "",
    };
    if !query.text.is_empty() {
        words.push(format!("{prefix}{}", query.text));
    }
    if !query.language.is_empty() {
        words.push(format!("lang:{}", query.language));
    }
    if !query.kind.is_empty() {
        words.push(format!("kind:{}", query.kind));
    }
    for exclude in query.path.excludes() {
        if exclude != ".git" {
            words.push(format!("-file:{exclude}"));
        }
    }
    words.push(format!("file:{directory}/"));
    words.join(" ")
}
