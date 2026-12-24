//! Free-text query shapes and the lexical lanes they run. A literal `"…"`
//! query runs only the phrase lane. Other text runs, in fusion order: exact
//! definitions (for `A::b`, lane D's qualified definitions), identifier
//! occurrences (one identifier-shaped token), phrase and all-terms lanes (two
//! or more terms), the any-term lane, and filenames.
use super::{
    BoundPathFilter, HitColumns, HitRowReader, LaneHits, Query, declarations, file_hits,
    file_ranking, lexical_hits,
    qualified_name::QualifiedName,
    telemetry::{Lane, LaneOutcome, RetrievalTrace},
};
use crate::{
    index_error::Result,
    results::Hit,
    store::{NamedFile, OccurrenceLookup, Store},
};
use rusqlite::params;

#[cfg(test)]
mod tests;

/// FTS5 expressions and token shape derived from one free-text query.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ConceptQuery {
    /// Any term; absent for literals and term-free text.
    pub any_terms: Option<String>,
    /// Every term, adjacent and in order; literals and two or more terms.
    pub phrase: Option<String>,
    /// Every term within one region; two or more free-text terms.
    pub all_terms: Option<String>,
    pub identifier: Option<IdentifierToken>,
    /// The text was one `"…"` literal.
    pub literal: bool,
}

/// A single token shaped like code: it has `_`, `::`, a lower-to-upper case
/// change, or letters mixed with digits. `a::b::c` names `c` in `b`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct IdentifierToken {
    pub name: String,
    pub qualifier: Option<String>,
}

impl ConceptQuery {
    pub(super) fn parse(text: &str) -> Self {
        let text = text.trim();
        let literal = text.len() >= 2
            && text.starts_with('"')
            && text.ends_with('"')
            && !text[1..text.len() - 1].contains('"');
        let body = if literal {
            &text[1..text.len() - 1]
        } else {
            text
        };
        let terms: Vec<&str> = body
            .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
            .filter(|term| !term.is_empty())
            .collect();
        if terms.is_empty() {
            return Self {
                literal,
                ..Self::default()
            };
        }
        let quoted: Vec<String> = terms.iter().map(|term| format!("\"{term}\"")).collect();
        let phrase = (literal || terms.len() > 1).then(|| format!("\"{}\"", terms.join(" ")));
        if literal {
            return Self {
                phrase,
                literal,
                ..Self::default()
            };
        }
        Self {
            any_terms: Some(super::fts_terms(body)),
            all_terms: (terms.len() > 1).then(|| quoted.join(" AND ")),
            phrase,
            identifier: IdentifierToken::parse(text),
            literal,
        }
    }
}

impl IdentifierToken {
    fn parse(text: &str) -> Option<Self> {
        let segments: Vec<&str> = text.split("::").collect();
        let identifier_segment = |segment: &&str| {
            !segment.is_empty() && segment.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
        };
        if !segments.iter().all(identifier_segment) || !text.chars().any(char::is_alphabetic) {
            return None;
        }
        let chars: Vec<char> = text.chars().collect();
        let camel = chars
            .windows(2)
            .any(|pair| pair[0].is_lowercase() && pair[1].is_uppercase());
        let digits = chars.iter().any(char::is_ascii_digit);
        if segments.len() == 1 && !text.contains('_') && !camel && !digits {
            return None;
        }
        Some(Self {
            name: segments[segments.len() - 1].to_owned(),
            qualifier: (segments.len() > 1).then(|| segments[segments.len() - 2].to_owned()),
        })
    }
}

/// Runs the lexical lanes after `exact` in fusion order; returns them with
/// whether any lane reached its candidate cap.
pub(super) fn concept_lanes(
    store: &Store,
    query: &Query,
    paths: &BoundPathFilter,
    concept: &ConceptQuery,
    exact: LaneHits,
    trace: &mut RetrievalTrace,
) -> Result<(Vec<Vec<Hit>>, bool)> {
    let mut truncated = exact.truncated;
    let mut lanes = Vec::with_capacity(6);
    lanes.push(exact.hits);
    let mut add = |lane: Result<LaneHits>| -> Result<()> {
        let lane = lane?;
        truncated |= lane.truncated;
        lanes.push(lane.hits);
        Ok(())
    };
    if let Some(identifier) = &concept.identifier {
        if identifier.qualifier.is_some() {
            let name = QualifiedName::parse(&query.text);
            add(recorded(trace, Lane::ExactIdentifier, || {
                declarations::qualified_hits(store, &name, paths, &query.language, &query.kind)
            }))?;
        }
        add(recorded(trace, Lane::IdentifierOccurrence, || {
            occurrence_hits(store, query, paths, identifier)
        }))?;
    }
    if let Some(phrase) = &concept.phrase {
        add(recorded(trace, Lane::Phrase, || {
            relabeled(lexical_hits(store, query, paths, phrase), "phrase")
        }))?;
    }
    if let Some(all_terms) = &concept.all_terms {
        add(recorded(trace, Lane::AllTerms, || {
            relabeled(lexical_hits(store, query, paths, all_terms), "all_terms")
        }))?;
    }
    if let Some(any_terms) = &concept.any_terms {
        add(recorded(trace, Lane::Lexical, || {
            lexical_hits(store, query, paths, any_terms)
        }))?;
        if query.kind.is_empty() || query.kind == "file" {
            add(recorded(trace, Lane::File, || {
                file_hits(store, query, paths)
            }))?;
        }
    }
    Ok((lanes, truncated))
}

/// Tags an FTS5 lane's hits with the lane that found them.
fn relabeled(lane: Result<LaneHits>, provenance: &str) -> Result<LaneHits> {
    let mut lane = lane?;
    for hit in &mut lane.hits {
        hit.set_provenance(Some(provenance));
    }
    Ok(lane)
}

/// Records one lane's outcome and candidates in `trace`.
pub(super) fn recorded(
    trace: &mut RetrievalTrace,
    lane: Lane,
    run: impl FnOnce() -> Result<LaneHits>,
) -> Result<LaneHits> {
    let started = std::time::Instant::now();
    let outcome = run();
    trace.record(
        lane,
        started,
        outcome
            .as_ref()
            .map_or(&[][..], |lane| lane.hits.as_slice()),
        LaneOutcome::from_result(&outcome, false),
        outcome.as_ref().is_ok_and(|lane| lane.truncated),
    );
    outcome
}

/// Files with an occurrence named exactly `identifier.name` (and, when
/// qualified, an occurrence of the qualifier), most uses first. Each file is
/// represented by the region around its first declaration or use, imports last.
fn occurrence_hits(
    store: &Store,
    query: &Query,
    paths: &BoundPathFilter,
    identifier: &IdentifierToken,
) -> Result<LaneHits> {
    let limit = file_ranking::FILE_CANDIDATE_LIMIT;
    let mut lookup = OccurrenceLookup::new(&store.conn, &identifier.name)?;
    let mut regions = store.conn.prepare_cached(
        "SELECT start,\"end\",name,kind FROM regions
         WHERE file_id=?1 AND (?2='' OR kind=?2) ORDER BY id",
    )?;
    let mut matched: Vec<MatchedFile> = Vec::new();
    for file in lookup.files(&paths.sql_clause("f.path"), &query.language)? {
        if let Some(qualifier) = &identifier.qualifier
            && !lookup.file_has(&file, qualifier)?
        {
            continue;
        }
        let Some(mut spans) = super::unless_unreadable(store, &file, lookup.spans(&file))? else {
            continue;
        };
        spans.sort_by_key(|span| match span.role.as_ref() {
            "declaration" => 0,
            "import" | "import_path" => 2,
            _ => 1,
        });
        let regions = regions
            .query_map(params![file.id, query.kind], |row| {
                Ok(NamedRegion {
                    start: row.get(0)?,
                    end: row.get(1)?,
                    name: row.get(2)?,
                    kind: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut within = spans.iter().filter_map(|span| {
            regions
                .iter()
                .find(|region| region.start <= span.start && span.end <= region.end)
        });
        let Some(region) = within.next().cloned() else {
            continue;
        };
        matched.push(MatchedFile {
            uses: 1 + within.count(),
            file,
            region,
        });
    }
    // Files arrive in path order, which a stable sort keeps among equals.
    matched.sort_by_key(|found| std::cmp::Reverse(found.uses));
    let mut reader = HitRowReader::new(store)?;
    let mut hits = matched
        .iter()
        .take(limit + 1)
        .map(|found| {
            reader.hit(&HitColumns {
                path: &found.file.path,
                revision: &found.file.revision,
                start: found.region.start as usize,
                end: found.region.end as usize,
                name: &found.region.name,
                kind: &found.region.kind,
                container: None,
                provenance: "identifier_occurrence",
            })
        })
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(super::cap_hits(&mut hits, limit))
}

/// A file with the identifier, and the region around its best occurrence.
struct MatchedFile {
    file: NamedFile,
    region: NamedRegion,
    uses: usize,
}

#[derive(Clone)]
struct NamedRegion {
    name: Box<str>,
    kind: Box<str>,
    start: u32,
    end: u32,
}
