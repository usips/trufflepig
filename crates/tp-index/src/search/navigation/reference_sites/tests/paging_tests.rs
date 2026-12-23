use super::*;

#[test]
fn more_reaches_every_site_of_a_large_ambiguous_refs_answer() {
    let definitions: String = (0..30)
        .map(|owner| format!("impl A{owner} {{ fn make() {{}} }}\n"))
        .collect();
    let calls = format!("fn go() {{\n{}}}\n", "    other.make();\n".repeat(700));
    let (_root, _cache, store) = fixture(&[
        ("src/defs.rs", definitions.as_bytes()),
        ("src/calls.rs", calls.as_bytes()),
    ]);
    let found = references(&store, &reference_query("make").unwrap()).unwrap();
    assert!(!found.truncated, "{:?}", found.coverage);
    assert_eq!(found.coverage["reference_sites"], 730);
    let id = results::save(&store, found).unwrap();

    let budget = tp_runtime::output::OutputBudget::new(20_000).unwrap();
    let mut seen = HashSet::new();
    let mut cursor = Some(format!("{id}@0"));
    while let Some(next) = cursor {
        let page = results::more(&store, &next, 200, &budget).unwrap();
        let page: serde_json::Value = serde_json::from_str(&page).unwrap();
        for hit in page["hits"].as_array().unwrap() {
            assert!(seen.insert((hit["file"].to_string(), hit["start_line"].as_u64())));
        }
        cursor = page["next"].as_str().map(str::to_owned);
    }
    assert_eq!(seen.len(), 730);
}
