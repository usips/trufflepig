use super::*;
use crate::results::{decode, encode_bounded};
use serde_json::{Value, json};

fn target(index: usize) -> DefinitionTarget {
    DefinitionTarget::new(
        format!("src/module_{index}.rs"),
        format!("{index:064x}"),
        index,
        index + 9,
        "new",
    )
}

fn round_trip(entries: &[ResultEntry]) -> Vec<ResultEntry> {
    let (payload, kept) = encode_bounded(entries.len(), |keep| {
        Ok(PackedEntries::pack(entries[..keep].iter()))
    })
    .unwrap();
    assert_eq!(kept, entries.len());
    let packed: PackedEntries = decode(&payload).unwrap();
    packed.window("0123456789ab", 0..packed.len()).unwrap()
}

fn as_json(entries: &[ResultEntry]) -> Vec<Value> {
    entries
        .iter()
        .map(|entry| serde_json::to_value(entry).unwrap())
        .collect()
}

#[test]
fn packing_keeps_every_field_of_every_optional_combination() {
    let mut entries: Vec<ResultEntry> = (0..256usize)
        .map(|bits| {
            let on = |bit: usize| bits & 1 << bit != 0;
            let mut hit = Hit::new(
                format!("src/{}.rs", bits % 7),
                bits,
                900,
                3,
                4,
                "run",
                "call",
            )
            .with_revision(on(0).then_some("a".repeat(64)))
            .with_container(on(1).then_some("Owner"))
            .with_provenance(on(2).then_some("resolver"))
            .with_resolution(on(3).then_some("candidate"))
            .with_target(on(4).then(|| target(bits)))
            .with_candidates((0..if on(5) { bits % 5 } else { 0 }).map(target).collect())
            .with_snippet(on(6).then(|| Snippet::new(bits, "let value = run();")));
            hit.differs = on(7);
            hit.set_repeats(on(1).then_some(bits + 2));
            ResultEntry::LiveSource(hit)
        })
        .collect();
    let commit = json!({"entry":"commit","repository":"r","commit":"a".repeat(40),"parent":null,
        "summary":"s","committer_time":-5});
    entries.insert(9, serde_json::from_value(commit).unwrap());
    for (index, entry) in entries.iter_mut().enumerate() {
        entry.set_handle(format!("0123456789ab:{}", index + 1));
    }

    assert_eq!(as_json(&round_trip(&entries)), as_json(&entries));
}

#[test]
fn a_window_carries_the_handles_of_the_whole_set() {
    let entries: Vec<ResultEntry> = (0..5)
        .map(|line| ResultEntry::LiveSource(Hit::new("a.rs", 0, 1, line, line, "a", "call")))
        .collect();
    let packed = PackedEntries::pack(entries.iter());
    let ResultEntry::LiveSource(hit) = &packed.window("0123456789ab", 3..4).unwrap()[0] else {
        panic!("expected a live hit");
    };
    assert_eq!((hit.handle.as_ref(), hit.start_line), ("0123456789ab:4", 3));
    assert!(packed.window("0123456789ab", 3..6).is_err());
}

#[test]
fn equal_candidate_lists_are_stored_and_expanded_once() {
    let entries: Vec<ResultEntry> = (0..500)
        .map(|line| {
            let candidates = (0..31).map(target).collect();
            let hit = Hit::new("a.rs", line, line + 1, line, line, "new", "call");
            ResultEntry::LiveSource(hit.with_candidates(candidates))
        })
        .collect();
    let packed = PackedEntries::pack(entries.iter());
    assert_eq!(
        (packed.candidate_lists.len(), packed.targets.len()),
        (1, 31)
    );

    let expanded = packed.window("0123456789ab", 0..500).unwrap();
    let list = |index: usize| match &expanded[index] {
        ResultEntry::LiveSource(hit) => hit.candidates().as_ptr(),
        _ => panic!("expected a live hit"),
    };
    assert_eq!(list(0), list(499));
}

#[test]
fn a_dangling_table_index_is_an_error_instead_of_a_wrong_hit() {
    let entry = ResultEntry::LiveSource(Hit::new("a.rs", 0, 1, 1, 1, "a", "call"));
    let mut stored = serde_json::to_value(PackedEntries::pack([entry].iter())).unwrap();
    stored["strings"] = json!([]);
    let packed: PackedEntries = serde_json::from_value(stored).unwrap();
    let error = packed.window("0123456789ab", 0..1).unwrap_err();
    assert!(error.to_string().contains("result_unavailable"), "{error}");
}
