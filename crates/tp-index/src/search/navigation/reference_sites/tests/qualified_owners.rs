use super::super::{
    reference_query, reference_summary, references, references_with_limit,
    site_owner::written_owner,
};
use crate::{search::tests::fixture, store::MAX_CANDIDATES};

#[test]
fn qualified_refs_judge_sites_whose_candidate_list_was_cut() {
    // More `new` definitions than one candidate list holds, as in any large crate.
    let mut crowd = String::new();
    for index in 0..MAX_CANDIDATES + 6 {
        crowd.push_str(&format!(
            "pub struct T{index};\nimpl T{index} {{ pub fn new() -> Self {{ T{index} }} }}\n"
        ));
    }
    let (_root, _cache, store) = fixture(&[
        ("a/src/crowd.rs", crowd.as_bytes()),
        (
            "z/src/budget.rs",
            b"pub struct Budget;\nimpl Budget {\n    pub fn new() -> Self { Budget }\n}\n",
        ),
        (
            "b/src/caller.rs",
            b"use outside::*;\nfn go(other: Other) {\n    Budget::new();\n    Budget::<u8>::new();\n    SubBudget::new();\n    other.new();\n}\n",
        ),
    ]);
    let found = |text: &str| {
        let set = references(&store, &reference_query(text).unwrap()).unwrap();
        let lines: Vec<_> = set
            .hits
            .iter()
            .map(|hit| format!("{}:{}", hit.path, hit.start_line))
            .collect();
        (lines, reference_summary(&set.coverage).unwrap())
    };
    let (lines, summary) = found("Budget::new");
    assert_eq!(
        lines,
        [
            "z/src/budget.rs:3",
            "b/src/caller.rs:3",
            "b/src/caller.rs:4"
        ]
    );
    assert_eq!(
        summary,
        "refs 3 sites in 2 files, 1 unresolved `new` site left out: `refs new`"
    );
    // Totals count owned sites once, listed or omitted; undecided ones stay apart.
    let capped =
        references_with_limit(&store, &reference_query("Budget::new").unwrap(), 1).unwrap();
    assert_eq!(capped.hits.len(), 1);
    assert_eq!(capped.coverage["reference_sites"], 3);
    assert_eq!(crate::results::omitted_hits(&capped.coverage), 2);
    assert_eq!(capped.coverage["reference_sites_undecided"], 1);
    // An owner inside the cut list must not claim every other type's calls.
    let (lines, _) = found("T0::new");
    assert_eq!(lines, ["a/src/crowd.rs:2"]);
}

#[test]
fn the_written_owner_is_the_identifier_before_the_name() {
    let owner = |text: &str| {
        written_owner(text.as_bytes(), text.len()).map(|owner| {
            (
                String::from_utf8(owner.name.to_vec()).unwrap(),
                owner.scoped,
            )
        })
    };
    let budget = Some(("Budget".to_owned(), true));
    for text in [
        "Budget::",
        "crate::Budget::",
        "Budget::<Vec<u8>>::",
        "Budget :: ",
    ] {
        assert_eq!(owner(text), budget, "{text}");
    }
    assert_eq!(owner("SubBudget::"), Some(("SubBudget".to_owned(), true)));
    assert_eq!(owner("budget."), Some(("budget".to_owned(), false)));
    for text in ["Budget", "make().", "", "> :: "] {
        assert_eq!(owner(text), None, "{text}");
    }
}
