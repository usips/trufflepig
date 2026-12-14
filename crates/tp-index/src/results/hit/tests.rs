use super::{DefinitionTarget, Hit, Snippet};
use crate::results::ResultEntry;
use serde_json::{Value, json};
use std::num::NonZeroU32;

#[test]
fn hit_wire_json_round_trips_empty_extras_with_null_revision() {
    let hit = Hit::new("src/lib.rs", 10, 42, 2, 5, "alpha", "function");
    let value = serde_json::to_value(&hit).unwrap();
    assert_eq!(
        value,
        json!({
            "path": "src/lib.rs",
            "revision": null,
            "start": 10,
            "end": 42,
            "start_line": 2,
            "end_line": 5,
            "name": "alpha",
            "kind": "function",
        })
    );
    let decoded: Hit = serde_json::from_value(value).unwrap();
    assert!(decoded.handle.is_empty());
    assert_eq!(decoded.path.as_ref(), "src/lib.rs");
    assert_eq!(decoded.revision(), None);
    assert_eq!((decoded.start, decoded.end), (10, 42));
    assert_eq!((decoded.start_line, decoded.end_line), (2, 5));
    assert_eq!(decoded.name.as_ref(), "alpha");
    assert_eq!(decoded.kind.as_ref(), "function");
    assert!(decoded.extras.is_none());
    assert_eq!(decoded.repeats, None);
    assert!(!decoded.differs);
}

#[test]
fn hit_wire_json_round_trips_populated_extras_and_result_entry() {
    let mut hit = Hit::new("src/lib.rs", 4, 28, 1, 3, "run", "method")
        .with_revision(Some("rev1"))
        .with_container(Some("Engine"))
        .with_provenance(Some("exact_identifier"))
        .with_resolution(Some("resolved"))
        .with_candidates(vec![DefinitionTarget::new("src/a.rs", "rev2", 0, 8, "run")])
        .with_target(Some(DefinitionTarget::new("src/b.rs", "rev3", 2, 9, "run")))
        .with_snippet(Some(Snippet::new(2, "fn run() {}")));
    hit.handle = "000000000000:1".into();
    hit.repeats = NonZeroU32::new(3);
    hit.differs = true;

    let value = serde_json::to_value(&hit).unwrap();
    assert_eq!(
        value,
        json!({
            "handle": "000000000000:1",
            "path": "src/lib.rs",
            "revision": "rev1",
            "start": 4,
            "end": 28,
            "start_line": 1,
            "end_line": 3,
            "name": "run",
            "kind": "method",
            "container": "Engine",
            "provenance": "exact_identifier",
            "resolution": "resolved",
            "candidates": [{"path": "src/a.rs", "revision": "rev2", "name": "run", "start": 0, "end": 8}],
            "target": {"path": "src/b.rs", "revision": "rev3", "name": "run", "start": 2, "end": 9},
            "snippet": {"line": 2, "text": "fn run() {}"},
            "repeats": 3,
            "differs": true,
        })
    );
    let decoded: Hit = serde_json::from_value(value).unwrap();
    assert_eq!(decoded.handle.as_ref(), "000000000000:1");
    assert_eq!(decoded.revision(), Some("rev1"));
    assert_eq!(decoded.container(), Some("Engine"));
    assert_eq!(decoded.provenance(), Some("exact_identifier"));
    assert_eq!(decoded.resolution(), Some("resolved"));
    assert_eq!(decoded.candidates().len(), 1);
    assert_eq!(decoded.target().unwrap().path.as_ref(), "src/b.rs");
    assert_eq!(decoded.snippet(), Some(&Snippet::new(2, "fn run() {}")));
    assert_eq!(decoded.repeats_usize(), Some(3));
    assert!(decoded.differs);

    let entry = ResultEntry::LiveSource(hit);
    let entry_json: Value = serde_json::to_value(&entry).unwrap();
    assert_eq!(entry_json["entry"], "live_source");
    let roundtrip: ResultEntry = serde_json::from_value(entry_json).unwrap();
    assert!(matches!(roundtrip, ResultEntry::LiveSource(ref h) if h.revision() == Some("rev1")));
}

#[test]
fn hit_wire_json_ignores_unknown_fields() {
    let value = json!({
        "path": "src/lib.rs",
        "revision": null,
        "start": 0,
        "end": 1,
        "start_line": 1,
        "end_line": 1,
        "name": "a",
        "kind": "function",
        "future_field": [1, 2, 3],
    });
    let decoded: Hit = serde_json::from_value(value).unwrap();
    assert_eq!(decoded.path.as_ref(), "src/lib.rs");
    assert!(decoded.extras.is_none());
}
