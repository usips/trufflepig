//! PHP `refs A::b`: every use of `b` is listed, omitted, undecided, or shown to be another class's.
use super::super::{reference_query, references_with_limit};
use crate::{
    results::{MAX_HITS, omitted_hits},
    search::tests::fixture,
    store::{MAX_CANDIDATES, Store},
};

/// Site counts of one `refs` answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tally {
    owned: u64,
    undecided: u64,
}

fn tally(store: &Store, name: &str) -> Tally {
    let query = reference_query(name).unwrap();
    let [full, capped] = [MAX_HITS, 1].map(|limit| {
        let set = references_with_limit(store, &query, limit).unwrap();
        let listed: u64 = set
            .hits
            .iter()
            .map(|hit| hit.repeats_usize().unwrap_or(1) as u64)
            .sum();
        let owned = set.coverage["reference_sites"].as_u64().unwrap();
        assert_eq!(
            listed + omitted_hits(&set.coverage),
            owned,
            "{name}, limit {limit}"
        );
        let undecided = &set.coverage["reference_sites_undecided"];
        Tally {
            owned,
            undecided: undecided.as_u64().unwrap_or(0),
        }
    });
    assert_eq!(full, capped, "{name}: a limit changes no count");
    full
}

/// Checks `refs OWNER::METHOD`, where `elsewhere` uses of METHOD are shown to be
/// another class's, against all uses of METHOD.
fn assert_tally(store: &Store, owner: &str, method: &str, expected: Tally, elsewhere: u64) {
    let every = tally(store, method);
    assert_eq!(every.undecided, 0);
    let name = format!("{owner}::{method}");
    let found = tally(store, &name);
    assert_eq!(found, expected, "{name}");
    assert_eq!(
        found.owned + found.undecided + elsewhere,
        every.owned,
        "{name}"
    );
}

/// `count` classes that each declare `run`, and one call on an unknown value.
fn crowd(count: usize) -> String {
    let mut source = String::from("<?php\n");
    for index in 0..count {
        source.push_str(&format!(
            "class C{index} {{ public function run() {{}} }}\n"
        ));
    }
    source.push_str("function drive($job) { $job->run(); }\n");
    source
}

#[test]
fn a_call_with_a_cut_candidate_list_is_undecided() {
    let source = crowd(MAX_CANDIDATES + 6);
    let (_root, _cache, store) = fixture(&[("many.php", source.as_bytes())]);
    // Neither a class inside the kept 64 nor one beyond them can claim the call.
    for owner in ["C3", "C69"] {
        let expected = Tally {
            owned: 1,
            undecided: 1,
        };
        assert_tally(&store, owner, "run", expected, MAX_CANDIDATES as u64 + 5);
    }
}

#[test]
fn a_list_of_exactly_the_limit_is_complete() {
    let source = crowd(MAX_CANDIDATES);
    let (_root, _cache, store) = fixture(&[("many.php", source.as_bytes())]);
    for owner in ["C0", "C63"] {
        let expected = Tally {
            owned: 2,
            undecided: 0,
        };
        assert_tally(&store, owner, "run", expected, MAX_CANDIDATES as u64 - 1);
    }
}
