mod xfcp;

use super::*;

#[test]
fn owned_context_preserves_provenance_and_rejects_generation_drift() {
    let root = tp_test_support::scratch_dir();
    let cache = tp_test_support::scratch_dir();
    std::fs::write(root.path().join("lib.rs"), "struct Engine {}\n").unwrap();
    let mut store = Store::open(root.path(), cache.path()).unwrap();
    store.index().unwrap();
    let mut set = map(&store, "").unwrap();
    let mut hit = set.hits.pop().unwrap();
    hit.handle = format!("{}:1", tp_kernel::identity::ResultSetId::generate()).into_boxed_str();
    let metadata = serde_json::json!({"member":"engine"});
    let budget = OutputBudget::new(600).unwrap();
    let output = context_entry(&store, set.generation, &hit, &budget, &metadata).unwrap();
    assert!(budget.fits(&output));
    let response: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(response["member"], "engine");
    assert_eq!(response["hit"]["handle"], hit.handle.as_ref());

    assert!(
        context_entry(
            &store,
            set.generation,
            &hit,
            &OutputBudget::new(1).unwrap(),
            &metadata
        )
        .unwrap_err()
        .to_string()
        .contains("budget_too_small")
    );
    std::fs::write(root.path().join("lib.rs"), "struct Replacement {}\n").unwrap();
    store.index().unwrap();
    assert!(
        context_entry(&store, set.generation, &hit, &budget, &metadata)
            .unwrap_err()
            .to_string()
            .contains("stale_result")
    );
}
