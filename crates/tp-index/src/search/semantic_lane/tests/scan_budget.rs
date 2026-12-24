//! The vector scan never costs a query its lexical answer.
use super::*;
use crate::search::{
    concept_query::ConceptQuery, file_ranking::FusionPolicy, path_prior::PathPrior,
    telemetry::RetrievalTrace,
};
use std::time::Duration;

#[test]
fn a_scan_out_of_time_leaves_the_lexical_answer() {
    let (_root, cache, store) = fixture(&[
        ("a.rs", b"fn lexical_needle() {}"),
        ("b.rs", b"fn other() {}"),
    ]);
    let vector = unit_vector(0);
    cache_vector(cache.path(), "fn other() {}", &vector);
    let lexical = prepared_search(&store, cache.path(), "needle", &vector).hits;
    let query = Query::parse("needle").unwrap();
    let concept = ConceptQuery::parse(&query.text);
    let prior = PathPrior::for_query(&query);
    let mut hits = lexical.clone();
    let mut coverage = serde_json::json!({});
    let truncated = super::super::append(
        &store,
        &query,
        &query.path.bind(&store.conn).unwrap(),
        cache.path(),
        &vector,
        &FusionPolicy::for_query(&query, &concept, &prior),
        &mut hits,
        &mut coverage,
        &mut RetrievalTrace::disabled(),
        &QueryDeadline::after(Duration::ZERO),
    )
    .unwrap();
    assert!(!truncated);
    let paths = |hits: &[crate::results::Hit]| {
        hits.iter()
            .map(|hit| hit.path.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(paths(&hits), paths(&lexical));
    assert_eq!(coverage["semantic_status"], "partial");
    let reason = coverage["semantic_reason"].as_str().unwrap();
    assert!(reason.starts_with("semantic_timeout"), "{reason}");
}

#[test]
fn a_scan_gets_at_most_half_of_the_query() {
    let short = super::super::scan_deadline(&QueryDeadline::after(Duration::from_millis(400)));
    assert!(short.remaining() <= Duration::from_millis(200));
    let long = super::super::scan_deadline(&QueryDeadline::start());
    assert!(long.remaining() <= super::super::SCAN_BUDGET);
    assert!(long.remaining() > super::super::SCAN_BUDGET / 2);
}
