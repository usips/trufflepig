use super::router_recovery_tests::PreparedWorkspace;
use crate::workspace::{
    retrieval::{
        MemberCommand, member_search::MemberRole, search_member, search_with_policy_using,
    },
    test_fixture::Fixture,
};
use serde_json::Value;
use std::time::Duration;
use tp_index::semantic_runtime::SemanticSession;
use tp_runtime::query_deadline::QueryDeadline;

/// Runs `words` from `engine` against published indexes only.
fn page(fixture: &Fixture, words: &[&str]) -> Value {
    let prepared = PreparedWorkspace::new(fixture, words);
    let output = search_with_policy_using(
        &prepared.request(),
        &mut SemanticSession::default(),
        search_member,
        |_, _| panic!("no owner was replaced"),
    )
    .unwrap();
    serde_json::from_str(&output).unwrap()
}

fn states(page: &Value) -> Vec<String> {
    page["coverage"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            format!(
                "{} {}",
                row["member"].as_str().unwrap(),
                row["state"].as_str().unwrap()
            )
        })
        .collect()
}

#[test]
fn a_scope_home_has_stays_home_and_names_the_workspace_command() {
    let fixture = Fixture::new();
    fixture.json("engine", &["search", "sym:SharedThing", "ws:all"]);
    let own = page(&fixture, &["search", "re:pack_marker", "file:lib.rs"]);
    assert_eq!(states(&own), ["engine searched"]);
    assert_eq!(
        own["scope"],
        "home (file: names home paths; ws:all searches 2 members): \
         `search 'ws:all re:pack_marker file:lib.rs'`"
    );
    // A path home lacks may belong to another member.
    std::fs::write(fixture.root.path().join("pack/kit.rs"), "// pack_kit\n").unwrap();
    fixture.json("engine", &["search", "pack_kit", "in:pack"]);
    let elsewhere = page(&fixture, &["search", "re:pack_kit", "file:kit.rs"]);
    assert_eq!(elsewhere["hits"][0]["member"], "pack", "{elsewhere}");
    assert_eq!(elsewhere["scope"], "all (no home hits)");
}

#[test]
fn members_without_a_published_index_are_named_not_started() {
    let fixture = Fixture::new();
    for member in ["engine", "pack"] {
        fixture.json(
            "engine",
            &["search", "sym:SharedThing", &format!("in:{member}")],
        );
    }
    let found = page(&fixture, &["search", "re:pack_marker"]);
    assert_eq!(found["hits"][0]["member"], "pack");
    assert_eq!(
        states(&found),
        ["engine searched", "pack searched", "upstream not_searched"]
    );
    assert_eq!(
        found["coverage"][2]["reason"],
        "no published index; `search 'in:upstream re:pack_marker'` starts one"
    );
    assert_eq!(
        found["scope"],
        "home and 1 of 2 other members (no home hits; not searched: upstream): \
         `search 'ws:all re:pack_marker'`"
    );
    assert_eq!(found["truncated"], true);
    assert!(!fixture.member_cache("upstream").exists());
}

#[test]
fn only_the_first_member_without_an_index_repeats_the_command() {
    let fixture = Fixture::new();
    fixture.json("engine", &["search", "sym:SharedThing", "in:engine"]);
    let found = page(&fixture, &["search", "re:nowhere_text"]);
    assert_eq!(
        found["coverage"][1]["reason"],
        "no published index; `search 'in:pack re:nowhere_text'` starts one"
    );
    assert_eq!(found["coverage"][2]["reason"], "no published index");
    assert_eq!(found["truncated"], true);
}

#[test]
fn widened_answers_come_from_current_bytes() {
    let fixture = Fixture::new();
    fixture.json("engine", &["search", "sym:SharedThing", "ws:all"]);
    std::fs::write(
        fixture.root.path().join("pack/lib.rs"),
        "// moved\npub struct SharedThing { pub pack_marker: u8 }\n",
    )
    .unwrap();
    let found = page(&fixture, &["search", "sym:pack_marker"]);
    assert_eq!(found["hits"][0]["member"], "pack", "{found}");
    assert_eq!(found["hits"][0]["start_line"], 2, "{found}");
}

#[test]
fn a_spent_widening_limit_keeps_hits_and_names_the_rest() {
    let fixture = Fixture::new();
    fixture.json("engine", &["search", "sym:SharedThing", "ws:all"]);
    let prepared = PreparedWorkspace::new(&fixture, &["search", "re:pack_marker"]);
    let mut request = prepared.request();
    request.deadline = QueryDeadline::after(Duration::from_secs(2));
    let output = search_with_policy_using(
        &request,
        &mut SemanticSession::default(),
        |request, command: &MemberCommand<'_>, member, role, map_miss| {
            let searched = search_member(request, command, member, role, map_miss);
            if role == MemberRole::Widened {
                std::thread::sleep(request.deadline.remaining());
            }
            searched
        },
        |_, _| panic!("no owner was replaced"),
    )
    .unwrap();
    let found: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(found["hits"][0]["member"], "pack", "{found}");
    assert_eq!(
        states(&found),
        ["engine searched", "pack searched", "upstream not_searched"]
    );
    assert_eq!(
        found["coverage"][2]["reason"],
        "widening time limit reached"
    );
    assert!(
        found["scope"]
            .as_str()
            .unwrap()
            .contains("not searched: upstream"),
        "{found}"
    );
}
