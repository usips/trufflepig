//! Re-run ordinary search lanes against bounded current-file snapshots.
use super::{Query, search_prepared, telemetry::RetrievalTrace};
use crate::{
    index_error::Result,
    results::Hit,
    source,
    store::{Store, current_source},
};
use tp_extract::Extraction;
use tp_kernel::identity::ContentRevision;
use tp_runtime::query_deadline::QueryDeadline;

/// Runs the normal exact, occurrence, lexical, and filename lanes on one current file.
pub fn search_file(
    parent: &Store,
    query: &Query,
    path: &str,
    bytes: &[u8],
    extraction: &Extraction,
    deadline: &QueryDeadline,
) -> Result<(Vec<Hit>, bool)> {
    let current = Store::unpublished(&parent.root, parent.results_cache())?
        .with_query_deadline(deadline.clone());
    current_source::insert(&current, path, bytes, extraction)?;
    let mut trace = RetrievalTrace::disabled();
    let result = search_prepared(
        &current,
        query,
        parent.results_cache(),
        None,
        None,
        &mut trace,
        deadline,
    )?;
    Ok((result.hits, result.truncated))
}

/// Runs `refs` against one current file's extracted occurrences.
///
/// Only unqualified names without cross-file definition `kind:` filters should
/// be re-extracted from one file; cross-file targets cannot be proved alone.
pub fn refs_file(
    parent: &Store,
    query: &Query,
    path: &str,
    bytes: &[u8],
    extraction: &Extraction,
    deadline: &QueryDeadline,
) -> Result<(Vec<Hit>, bool)> {
    let mut current = Store::unpublished(&parent.root, parent.results_cache())?
        .with_query_deadline(deadline.clone());
    current_source::insert(&current, path, bytes, extraction)?;
    current_source::resolve_name_candidates(&mut current)?;
    // The caller already bound `query.path` against the full parent index.
    let single_query = Query {
        text: query.text.clone(),
        path: super::PathFilter::default(),
        language: query.language.clone(),
        kind: query.kind.clone(),
        mode: super::QueryMode::FreeText,
    };
    let mut result = super::references(&current, &single_query)?;
    for hit in &mut result.hits {
        let provenance = match hit.provenance() {
            Some(provenance) => format!("current_source:{provenance}"),
            None => "current_source:refs".to_owned(),
        };
        hit.set_provenance(Some(provenance));
    }
    Ok((result.hits, result.truncated))
}

/// A current-source placeholder for an old semantic candidate whose vector is stale.
pub fn semantic_representative(
    query: &Query,
    path: &str,
    bytes: &[u8],
    extraction: &Extraction,
) -> Option<Hit> {
    let definition = if query.kind.is_empty() || query.kind == "file" {
        None
    } else {
        Some(
            extraction
                .definitions
                .iter()
                .find(|definition| definition.kind == query.kind.as_str())?,
        )
    };
    let revision = ContentRevision::of(bytes).to_string();
    let (start, end, name, kind, container) =
        definition.map_or((0, 0, path, "file", None), |definition| {
            (
                definition.start_usize(),
                definition.end_usize(),
                definition.name.as_ref(),
                definition.kind.as_str(),
                definition.container.as_deref(),
            )
        });
    let (start_line, end_line) = source::line_span(bytes, start, end);
    let snippet = super::snippets::preview(
        bytes,
        start,
        end,
        start_line,
        &super::snippets::preview_terms(&query.text),
        name,
    );
    Some(
        Hit::new(path, start, end, start_line, end_line, name, kind)
            .with_revision(Some(revision))
            .with_container(container)
            .with_provenance(Some("semantic_unverified"))
            .with_snippet(snippet),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_representative_previews_current_file_bytes() {
        let bytes = b"pub struct CurrentSemanticName;\n";
        let extraction = tp_extract::extract("src/lib.rs", bytes);
        let query = Query::parse("CurrentSemanticName").unwrap();
        let hit = semantic_representative(&query, "src/lib.rs", bytes, &extraction).unwrap();
        let revision = ContentRevision::of(bytes).to_string();

        assert_eq!(hit.revision(), Some(revision.as_str()));
        assert!(
            hit.snippet()
                .is_some_and(|snippet| snippet.text.contains("CurrentSemanticName"))
        );
    }
}
