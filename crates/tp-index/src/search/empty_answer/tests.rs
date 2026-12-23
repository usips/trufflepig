use crate::search::{Query, explain_empty, search, tests::fixture};
use tp_runtime::query_deadline::QueryDeadline;

const FILES: &[(&str, &[u8])] = &[
    (
        "src/door.rs",
        b"pub struct DoorIndex;\npub fn open_door() { helper::shut(); }\n",
    ),
    ("src/wall.rs", b"pub struct Wall;\n"),
    ("web/door.ts", b"export const doorTitle = 'it';\n"),
];

fn explain(text: &str) -> Option<String> {
    let (_root, cache, store) = fixture(FILES);
    let query = Query::parse(text).unwrap();
    let found = search(&store, &query, false, cache.path()).unwrap();
    assert!(found.hits.is_empty(), "{text}: {:?}", found.hits);
    let explained = found.coverage["filter_diagnosis"]
        .as_str()
        .map(str::to_owned);
    let direct =
        explain_empty(&store, &query, None, cache.path(), &QueryDeadline::start()).unwrap();
    assert_eq!(explained, direct);
    explained
}

#[test]
fn a_scoped_miss_names_where_the_text_is_and_the_wider_command() {
    assert_eq!(
        explain("re:DoorIndex file:web/ -file:zz").unwrap(),
        "file:web/ matched 1 indexed path; found outside file: in src/door.rs: `search 're:DoorIndex'`"
    );
    assert_eq!(
        explain("open_door file:src/wall.rs").unwrap(),
        "file:src/wall.rs matched 1 indexed path; found outside file: in src/door.rs: `search 'open_door'`"
    );
    assert_eq!(
        explain("sym:DoorIndex file:src/wall.rs lang:rust").unwrap(),
        "file:src/wall.rs matched 1 indexed path; found outside file: in src/door.rs: `search 'sym:DoorIndex lang:rust'`"
    );
}

#[test]
fn letter_case_and_kind_explain_a_miss_inside_the_scope() {
    assert_eq!(
        explain("re:doorindex file:src/").unwrap(),
        "file:src/ matched 2 indexed paths; found in another letter case in src/door.rs: `search 're:(?i)doorindex file:src/'`"
    );
    assert_eq!(
        explain("re:DoorIndex kind:function").unwrap(),
        "found without kind: in src/door.rs: `search 're:DoorIndex'`"
    );
    assert_eq!(
        explain("sym:doorIndex").unwrap(),
        "defined in another letter case: `search 'sym:DoorIndex'`"
    );
}

#[test]
fn a_used_but_undefined_symbol_points_to_refs() {
    assert_eq!(
        explain("sym:shut").unwrap(),
        "no definition, but `shut` has 1 indexed use: `refs shut`"
    );
}

#[test]
fn absent_text_adds_nothing_and_quotes_survive_the_shell() {
    assert_eq!(explain("re:zebra"), None);
    assert_eq!(
        explain("re:zebra file:src/").unwrap(),
        "file:src/ matched 2 indexed paths"
    );
    assert_eq!(
        explain("re:'it' file:src/").unwrap(),
        "file:src/ matched 2 indexed paths; found outside file: in web/door.ts: `search 're:'\\''it'\\'''`"
    );
}

#[test]
fn a_selector_is_repeated_in_the_command() {
    let (_root, cache, store) = fixture(FILES);
    let query = Query::parse("re:Wall file:web/").unwrap();
    let text = explain_empty(
        &store,
        &query,
        Some("in:engine"),
        cache.path(),
        &QueryDeadline::start(),
    )
    .unwrap()
    .unwrap();
    assert!(text.ends_with("`search 'in:engine re:Wall'`"), "{text}");
}
