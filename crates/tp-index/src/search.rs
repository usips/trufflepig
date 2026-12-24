//! Deterministic exact, lexical and live-regex retrieval from one index snapshot.
mod bounded_reads;
mod concept_query;
mod current_bytes;
mod current_candidate_reads;
mod declarations;
mod empty_answer;
mod file_ranking;
mod hit_row_reader;
mod import_trail;
mod inheritance_context;
pub mod language_filter;
mod live;
mod navigation;
mod path_class;
pub mod path_filter;
mod path_prior;
mod qualified_name;
mod rerank_window;
#[doc(hidden)]
pub use rerank_window::RERANK_WINDOW;
#[cfg(feature = "semantic")]
mod semantic_lane;
mod snippets;
pub mod stateless;
pub mod telemetry;
#[cfg(test)]
mod tests;
pub use declarations::InvocationDirectory;
pub(crate) use declarations::similar_members;
pub use empty_answer::{explain_empty, shell_quoted};
pub(crate) use file_ranking::fuse_search_file_lanes as fuse_file_lanes;
use hit_row_reader::{HitColumns, HitRowReader, leave_out_unreadable, unless_unreadable};
pub(crate) use import_trail::{IMPORT_HOPS, trace_import_with_target};
pub use import_trail::{ImportHop, trace_import};
pub use navigation::context_entry;
pub(crate) use navigation::nearest_paths;
pub use navigation::{
    REFERENCE_COVERAGE_KEYS, context, map, map_miss, outline_extracted, reference_hit_tier,
    reference_query, reference_summary, reference_target_name, references,
    refs_requires_cross_file_resolution, update_reference_counts,
};
pub use path_filter::{BoundPathFilter, PathFilter};
pub(crate) use qualified_name::owner_name;
pub use rerank_window::{FinalRerank, RerankOutcome, RerankScorer};
pub use stateless::LiteralPrefilter;

use concept_query::ConceptQuery;
pub use current_bytes::{
    refs_file as refs_current_file, search_file as search_current_file, semantic_representative,
};
use file_ranking::FusionPolicy;
use path_prior::PathPrior;

use crate::{
    index_error::Result,
    results::{Hit, MAX_HITS, ResultSet},
    store::Store,
};
use rusqlite::params;
use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashSet},
};
use tp_kernel::{
    coded_error::{ErrorCode, format_chain},
    short_text::lane_reason,
};

/// How [`Query::text`] is interpreted across retrieval lanes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum QueryMode {
    #[default]
    FreeText,
    ExactSymbol,
    Regex,
}

const _: () = assert!(size_of::<QueryMode>() == 1);
const _: () = assert!(size_of::<Option<QueryMode>>() == 1);

/// Optional retrieval lanes enabled for a search request.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RetrievalLanes {
    #[default]
    LexicalOnly,
    Semantic,
    LexicalWithRerank,
    SemanticWithRerank,
}

const _: () = assert!(size_of::<RetrievalLanes>() == 1);

impl RetrievalLanes {
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "maps two CLI/session boolean flags directly onto the four-variant RetrievalLanes enum"
    )]
    pub const fn from_flags(semantic: bool, rerank: bool) -> Self {
        match (semantic, rerank) {
            (false, false) => Self::LexicalOnly,
            (true, false) => Self::Semantic,
            (false, true) => Self::LexicalWithRerank,
            (true, true) => Self::SemanticWithRerank,
        }
    }

    pub const fn semantic(self) -> bool {
        matches!(self, Self::Semantic | Self::SemanticWithRerank)
    }

    pub const fn rerank(self) -> bool {
        matches!(self, Self::LexicalWithRerank | Self::SemanticWithRerank)
    }
}

/// Borrowed execution context for [`search_with_session`].
pub struct SearchSession<'a> {
    pub lanes: RetrievalLanes,
    pub cache: &'a std::path::Path,
    pub session: &'a mut crate::semantic_runtime::SemanticSession,
    pub trace: &'a mut telemetry::RetrievalTrace,
    pub deadline: &'a tp_runtime::query_deadline::QueryDeadline,
}

#[derive(Default, Debug)]
pub struct Query {
    pub text: String,
    pub path: PathFilter,
    pub language: String,
    pub kind: String,
    pub mode: QueryMode,
}

const _: () = assert!(size_of::<Query>() <= 128);

impl Query {
    pub fn parse(input: &str) -> Result<Self> {
        let mut query = Self::default();
        let mut text = String::with_capacity(input.len());
        for chunk in input.split_inclusive(char::is_whitespace) {
            let word = chunk.trim_end();
            if let Some(value) = word.strip_prefix("file:") {
                query.path.include(value);
            } else if let Some(value) = word.strip_prefix("-file:") {
                query.path.exclude(value);
            } else if let Some(value) = word.strip_prefix("lang:") {
                query.language = language_filter::canonical_language(value)?.to_owned();
            } else if let Some(value) = word.strip_prefix("kind:") {
                query.kind = value.to_owned();
            } else {
                text.push_str(chunk);
            }
        }
        query.text = text.trim().to_owned();
        if let Some(text) = query.text.strip_prefix("sym:") {
            query.mode = QueryMode::ExactSymbol;
            query.text = text.to_owned();
        }
        if let Some(text) = query.text.strip_prefix("re:") {
            query.mode = QueryMode::Regex;
            query.text = text.to_owned();
        }
        if query.text.is_empty() && query.mode != QueryMode::FreeText {
            return Err(coded!(InvalidQuery, "empty prefixed query").into());
        }
        Ok(query)
    }

    pub const fn is_exact(&self) -> bool {
        matches!(self.mode, QueryMode::ExactSymbol)
    }

    pub const fn is_regex(&self) -> bool {
        matches!(self.mode, QueryMode::Regex)
    }

    /// Returns whether free text can use semantic retrieval or reranking.
    pub fn semantic_eligible(&self) -> bool {
        !self.text.is_empty() && self.mode == QueryMode::FreeText
    }
}

#[cfg(test)]
pub fn search(
    store: &Store,
    query: &Query,
    semantic: bool,
    cache: &std::path::Path,
) -> Result<ResultSet> {
    // Query inference precedes the snapshot. Candidate vectors use source bodies from that snapshot.
    let deadline = tp_runtime::query_deadline::QueryDeadline::start();
    let mut session = crate::semantic_runtime::SemanticSession::default();
    let mut trace = telemetry::RetrievalTrace::disabled();
    search_with_session(
        store,
        query,
        SearchSession {
            lanes: RetrievalLanes::from_flags(semantic, false),
            cache,
            session: &mut session,
            trace: &mut trace,
            deadline: &deadline,
        },
    )
}

pub fn search_with_session(
    store: &Store,
    query: &Query,
    options: SearchSession<'_>,
) -> Result<ResultSet> {
    use std::time::Instant;
    use telemetry::{Lane, LaneOutcome};
    let SearchSession {
        lanes,
        cache,
        session,
        trace,
        deadline,
    } = options;
    trace.begin(&store.root);
    let preparation_started = Instant::now();
    let semantic_enabled = lanes.semantic() && query.semantic_eligible();
    let (prepared, semantic_status) = match session.prepare(semantic_enabled, cache, &query.text) {
        Ok(prepared) => (prepared, None),
        Err(error) => {
            let locked = ErrorCode::SemanticCacheLocked.matches(&error);
            (None, Some((format_chain(&error), locked)))
        }
    };
    if semantic_enabled {
        trace.query_preparation_us = Some(telemetry::elapsed_us(preparation_started));
    }
    let preparation_us = trace.query_preparation_us;
    let reranker =
        (lanes.rerank() && query.semantic_eligible()).then_some(&*session as &dyn RerankScorer);
    let mut output = search_prepared(
        store,
        query,
        cache,
        prepared.as_ref(),
        reranker,
        trace,
        deadline,
    );
    if let (Some((status, locked)), Ok(result)) = (&semantic_status, &mut output) {
        result.coverage["semantic_status"] = if *locked { "partial" } else { "unavailable" }.into();
        result.coverage["semantic_reason"] = lane_reason(status).into();
        trace.record(
            Lane::Semantic,
            preparation_started,
            &[],
            LaneOutcome::Failed,
            false,
        );
        trace.explain_failure(Lane::Semantic, status);
        if let Some(generation) = trace.generation {
            trace.snapshot(generation, &result.coverage);
        }
    }
    trace.query_preparation_us = preparation_us;
    if let Ok(result) = &mut output {
        explain_if_empty(store, query, None, cache, deadline, result)?;
    }
    output
}

/// Adds [`explain_empty`]'s text to a complete answer without hits, and drops an
/// earlier explanation once the answer has some.
pub fn explain_if_empty(
    store: &Store,
    query: &Query,
    selector: Option<&str>,
    cache: &std::path::Path,
    deadline: &tp_runtime::query_deadline::QueryDeadline,
    result: &mut ResultSet,
) -> Result<()> {
    if !result.hits.is_empty() {
        if let Some(coverage) = result.coverage.as_object_mut() {
            coverage.remove("filter_diagnosis");
        }
        return Ok(());
    }
    if result.truncated {
        return Ok(());
    }
    if let Some(text) = explain_empty(store, query, selector, cache, deadline)? {
        result.coverage["filter_diagnosis"] = text.into();
    }
    Ok(())
}

/// Runs retrieval with a query embedding prepared once by the calling scope.
pub fn search_prepared(
    store: &Store,
    query: &Query,
    cache: &std::path::Path,
    semantic_query: Option<&crate::semantic_runtime::Embedding>,
    reranker: Option<&dyn RerankScorer>,
    trace: &mut telemetry::RetrievalTrace,
    deadline: &tp_runtime::query_deadline::QueryDeadline,
) -> Result<ResultSet> {
    trace.begin(&store.root);
    let snapshot = store.conn.unchecked_transaction()?;
    let generation = store.generation()?;
    let mut coverage = serde_json::to_value(store.coverage()?)?;
    trace.snapshot(generation, &coverage);
    let paths = query.path.bind(&store.conn)?;
    let concept = ConceptQuery::parse(&query.text);
    let prior = PathPrior::for_query(query);
    let policy = FusionPolicy::for_query(query, &concept, &prior);
    let (mut hits, mut truncated) = run_primary_lanes(
        store,
        query,
        &paths,
        &concept,
        &policy,
        cache,
        generation,
        &mut coverage,
        trace,
        deadline,
    )?;
    #[cfg(feature = "semantic")]
    if query.semantic_eligible()
        && !concept.literal
        && let Some(vector) = semantic_query
    {
        let refusion = FusionPolicy {
            lane_weights: false,
            prior_from_lane: 1,
            ..policy
        };
        truncated |= semantic_lane::append(
            store,
            query,
            &paths,
            cache,
            vector,
            &refusion,
            &mut hits,
            &mut coverage,
            trace,
            &semantic_lane::scan_deadline(deadline),
        )?;
    }
    #[cfg(not(feature = "semantic"))]
    let _ = semantic_query;
    if generation > 0
        && store.root == store.index_root()
        && !query.is_regex()
        && !query.text.is_empty()
    {
        current_candidate_reads::recheck(
            store,
            query,
            &mut hits,
            &mut coverage,
            &mut truncated,
            deadline,
        )?;
    }
    truncated |= leave_out_unreadable(store, &mut hits, &mut coverage);
    // Reranking follows the recheck: a hit replaced from current source carries
    // a revision with no indexed body, so it stays unscored in its fused place.
    if let Some(scorer) = reranker {
        rerank_window::apply(
            store,
            &query.text,
            &policy,
            cache,
            scorer,
            &mut hits,
            &mut coverage,
            trace,
            deadline,
        );
    }
    trace.snapshot(generation, &coverage);
    let mut seen = HashSet::with_capacity(hits.len());
    hits.retain(|hit| seen.insert((hit.path.clone(), hit.start, hit.end, hit.kind.clone())));
    if hits.len() > MAX_HITS {
        hits.truncate(MAX_HITS);
        truncated = true;
    }
    snippets::attach(store, &snippets::preview_terms(&query.text), &mut hits)?;
    if hits.is_empty()
        && let Some(diagnosis) =
            path_filter::diagnose_empty_filters(&store.conn, &paths, &query.language)?
    {
        coverage["filter_diagnosis"] = diagnosis.into();
    }
    snapshot.commit()?;
    Ok(ResultSet {
        generation,
        coverage,
        truncated,
        hits,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper carries borrowed search state for lexical and regex lanes"
)]
fn run_primary_lanes(
    store: &Store,
    query: &Query,
    paths: &BoundPathFilter,
    concept: &ConceptQuery,
    policy: &FusionPolicy,
    cache: &std::path::Path,
    generation: i64,
    coverage: &mut serde_json::Value,
    trace: &mut telemetry::RetrievalTrace,
    deadline: &tp_runtime::query_deadline::QueryDeadline,
) -> Result<(Vec<Hit>, bool)> {
    use std::time::Instant;
    use telemetry::{Lane, LaneOutcome};
    if query.is_regex() && query.kind == "file" {
        let files = concept_query::recorded(trace, Lane::File, || {
            filename_regex_hits(store, query, paths)
        })?;
        return Ok((files.hits, files.truncated));
    }
    if query.is_regex() {
        let mut hits = Vec::with_capacity(128);
        let mut truncated = false;
        let started = Instant::now();
        let outcome = live::live_regex(
            store,
            query,
            paths,
            cache,
            &mut hits,
            coverage,
            &mut truncated,
            deadline,
        );
        trace.record(
            Lane::LiveRegex,
            started,
            &hits,
            LaneOutcome::from_result(
                &outcome,
                live::LIVE_UNSEARCHED
                    .iter()
                    .any(|key| coverage[*key].as_u64().unwrap_or(0) > 0),
            ),
            truncated,
        );
        trace.snapshot(generation, coverage);
        outcome?;
        return Ok((hits, truncated));
    }
    let exact = concept_query::recorded(trace, Lane::ExactIdentifier, || {
        exact_hits(store, query, paths)
    })?;
    if !query.is_exact() && !query.text.is_empty() {
        let (lanes, truncated) =
            concept_query::concept_lanes(store, query, paths, concept, exact, trace)?;
        return Ok((fuse_file_lanes(lanes, policy), truncated));
    }
    if !query.is_exact() && (query.kind.is_empty() || query.kind == "file") {
        let files = concept_query::recorded(trace, Lane::File, || file_hits(store, query, paths))?;
        let truncated = exact.truncated || files.truncated;
        return Ok((fuse_file_lanes([exact.hits, files.hits], policy), truncated));
    }
    let truncated = exact.truncated;
    let mut hits = exact.hits;
    if query.is_exact() {
        // `sym:` pages lead with declarations, not imports that share the name.
        rank_definitions(&mut hits, &InvocationDirectory::root());
    }
    Ok((hits, truncated))
}

/// Every indexed definition named exactly `query.text` (or `Qualifier::name`),
/// honoring `file:`, `lang:`, and `kind:`, ranked nearest `origin` (see `declarations`).
pub fn definitions(
    store: &Store,
    query: &Query,
    origin: &InvocationDirectory,
) -> Result<ResultSet> {
    let snapshot = store.conn.unchecked_transaction()?;
    let generation = store.generation()?;
    let mut coverage = serde_json::to_value(store.coverage()?)?;
    let LaneHits {
        mut hits,
        mut truncated,
    } = declarations::declaration_hits(store, query, &query.path.bind(&store.conn)?)?;
    truncated |= leave_out_unreadable(store, &mut hits, &mut coverage);
    rank_definitions(&mut hits, origin);
    snippets::attach(store, &snippets::preview_terms(&query.text), &mut hits)?;
    snapshot.commit()?;
    Ok(ResultSet {
        generation,
        coverage,
        truncated,
        hits,
    })
}

/// The one ordering for definition hits from any source (index rows, worktree
/// re-extraction): path order, then `declarations::rank_declarations` (kind
/// tier, non-test before test, nearest `origin`), stable.
pub fn rank_definitions(hits: &mut [Hit], origin: &InvocationDirectory) {
    hits.sort_by(|a, b| (a.path.as_ref(), a.start, a.end).cmp(&(b.path.as_ref(), b.start, b.end)));
    declarations::rank_declarations(hits, origin);
}

#[derive(Debug)]
struct LaneHits {
    hits: Vec<Hit>,
    truncated: bool,
}

fn cap_lane(mut hits: Vec<Hit>) -> LaneHits {
    cap_hits(&mut hits, file_ranking::FILE_CANDIDATE_LIMIT)
}

fn cap_hits(hits: &mut Vec<Hit>, limit: usize) -> LaneHits {
    let truncated = hits.len() > limit;
    hits.truncate(limit);
    LaneHits {
        hits: std::mem::take(hits),
        truncated,
    }
}

fn exact_hits(store: &Store, query: &Query, paths: &BoundPathFilter) -> Result<LaneHits> {
    if query.is_exact() {
        return declarations::declaration_hits(store, query, paths);
    }
    let mut statement = store.conn.prepare(&exact_hits_sql(query, paths))?;
    let mut reader = HitRowReader::new(store)?;
    let hits = statement
        .query_map(
            params![
                query.text,
                query.language,
                query.kind,
                (file_ranking::FILE_CANDIDATE_LIMIT + 1) as i64
            ],
            |row| reader.read(row),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(cap_lane(hits))
}

fn exact_hits_sql(query: &Query, paths: &BoundPathFilter) -> String {
    // A `?1='' OR` test would keep SQLite off the name and kind indexes.
    let named = if query.text.is_empty() {
        "?1=''"
    } else {
        "d.name=?1"
    };
    let of_kind = if query.kind.is_empty() {
        "?3=''"
    } else {
        "d.kind=?3"
    };
    format!(
        "WITH ranked AS (
             SELECT f.path,f.revision,d.start,d.end,d.name,d.kind,d.container,
                    'exact_identifier' AS provenance,d.id,
                    ROW_NUMBER() OVER (
                        PARTITION BY f.path ORDER BY d.start,d.end,d.id
                    ) AS file_rank
             FROM definitions d
             JOIN files f ON f.id=d.file_id
             JOIN contents c ON c.revision=f.revision
             WHERE {named}{}
               AND (?2='' OR f.language=?2)
               AND {of_kind}
         )
         SELECT path,revision,start,end,name,kind,container,provenance
         FROM ranked
         WHERE file_rank=1
         ORDER BY path,start,end,id
         LIMIT ?4",
        paths.sql_clause("f.path")
    )
}

fn lexical_hits(
    store: &Store,
    query: &Query,
    paths: &BoundPathFilter,
    terms: &str,
) -> Result<LaneHits> {
    let mut statement = store.conn.prepare(&format!(
        "WITH ranked AS MATERIALIZED (
             SELECT f.path,f.revision,r.start,r.end,r.name,r.kind,NULL AS container,
                    'lexical' AS provenance,
                    bm25(documents,8.0,2.0,1.0,0.5) AS relevance,r.id
             FROM documents
             JOIN regions r ON r.id=documents.rowid
             JOIN files f ON f.id=r.file_id
             JOIN contents c ON c.revision=f.revision
             WHERE documents MATCH ?1{}
               AND (?2='' OR f.language=?2)
               AND (?3='' OR r.kind=?3)
         )
         ,numbered AS (
             SELECT ranked.*,
                    ROW_NUMBER() OVER (
                        PARTITION BY path ORDER BY relevance,start,end,id
                    ) AS file_rank
             FROM ranked
         )
         SELECT path,revision,start,end,name,kind,container,provenance
         FROM numbered
         WHERE file_rank=1
         ORDER BY relevance,path,start,end,id
         LIMIT ?4",
        paths.sql_clause("f.path")
    ))?;
    let mut reader = HitRowReader::new(store)?;
    let hits = statement
        .query_map(
            params![
                terms,
                query.language,
                query.kind,
                (file_ranking::FILE_CANDIDATE_LIMIT + 1) as i64
            ],
            |row| reader.read(row),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(cap_lane(hits))
}

fn fts_terms(text: &str) -> String {
    text.split(|ch: char| !ch.is_alphanumeric() && ch != '_')
        .filter(|s| !s.is_empty())
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn file_hits(store: &Store, query: &Query, paths: &BoundPathFilter) -> Result<LaneHits> {
    if !query.kind.is_empty() && query.kind != "file" {
        return Ok(LaneHits {
            hits: Vec::new(),
            truncated: false,
        });
    }
    let mut stmt = store.conn.prepare(&format!(
        "SELECT f.path,f.revision
         FROM files f
         WHERE (?1='' OR f.language=?1){}
         ORDER BY f.path",
        paths.sql_clause("f.path")
    ))?;
    let rows = stmt.query_map(params![query.language], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    let terms = query_terms(&query.text);
    let mut candidates = BinaryHeap::with_capacity(file_ranking::FILE_CANDIDATE_LIMIT + 1);
    let mut truncated = false;
    for row in rows {
        let (path, revision) = row?;
        let score = filename_score(&path, &terms);
        if score == 0 {
            continue;
        }
        let provenance = match score {
            3 => "filename_exact",
            2 => "filename_tokens",
            _ => "filename_partial",
        };
        let path_box = path.into_boxed_str();
        let candidate = FilenameCandidate {
            score,
            hit: Hit::new(path_box.clone(), 0, 0, 1, 1, path_box, "file")
                .with_revision(revision)
                .with_provenance(Some(provenance)),
        };
        candidates.push(candidate);
        if candidates.len() > file_ranking::FILE_CANDIDATE_LIMIT {
            candidates.pop();
            truncated = true;
        }
    }
    let mut candidates = candidates.into_vec();
    candidates.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| left.hit.path.cmp(&right.hit.path))
    });
    Ok(LaneHits {
        hits: candidates
            .into_iter()
            .map(|candidate| candidate.hit)
            .collect(),
        truncated,
    })
}

/// `re:PATTERN kind:file`: indexed paths the pattern matches, in path order.
fn filename_regex_hits(store: &Store, query: &Query, paths: &BoundPathFilter) -> Result<LaneHits> {
    let pattern = live::compile(&query.text)?;
    let mut statement = store.conn.prepare(&format!(
        "SELECT f.path,f.revision FROM files f
         WHERE (?1='' OR f.language=?1){}
         ORDER BY f.path",
        paths.sql_clause("f.path")
    ))?;
    let mut rows = statement.query(params![query.language])?;
    let mut hits = Vec::with_capacity(32);
    while let Some(row) = rows.next()? {
        let path = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        if !pattern.is_match(path.as_bytes()) {
            continue;
        }
        hits.push(
            Hit::new(path, 0, 0, 1, 1, path, "file")
                .with_revision(row.get::<_, Option<String>>(1)?)
                .with_provenance(Some("filename_regex")),
        );
        if hits.len() > file_ranking::FILE_CANDIDATE_LIMIT {
            break;
        }
    }
    Ok(cap_lane(hits))
}

struct FilenameCandidate {
    score: u8,
    hit: Hit,
}

impl Ord for FilenameCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        // The heap keeps the least useful candidate at its root for eviction.
        other
            .score
            .cmp(&self.score)
            .then_with(|| self.hit.path.cmp(&other.hit.path))
            .then_with(|| self.hit.start.cmp(&other.hit.start))
            .then_with(|| self.hit.end.cmp(&other.hit.end))
    }
}

impl PartialOrd for FilenameCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for FilenameCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for FilenameCandidate {}

fn query_terms(text: &str) -> Vec<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|term| !term.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn filename_score(path: &str, terms: &[String]) -> u8 {
    if terms.is_empty() {
        return 1;
    }
    let basename = path.rsplit('/').next().unwrap_or(path);
    let lower_basename = basename.to_lowercase();
    let lower_path = path.to_lowercase();
    let stem = basename.rsplit_once('.').map_or(basename, |(stem, _)| stem);
    if query_terms(stem) == terms {
        return 3;
    }
    if terms.iter().all(|term| lower_basename.contains(term)) {
        return 2;
    }
    if terms.iter().any(|term| lower_path.contains(term)) {
        return 1;
    }
    0
}
