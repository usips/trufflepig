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
    let scope = own["scope"].as_str().unwrap();
    assert!(
        scope.starts_with("home (file: names home paths; ws:all searches 2 members)"),
        "{scope}"
    );
    assert!(scope.contains(fixture.config.to_str().unwrap()), "{scope}");
    assert!(
        scope.ends_with("search 'ws:all re:pack_marker file:lib.rs'`"),
        "{scope}"
    );
    // A path home lacks may belong to another member.
    std::fs::write(fixture.root.path().join("pack/kit.rs"), "// pack_kit\n").unwrap();
    fixture.json("engine", &["search", "pack_kit", "in:pack"]);
    let elsewhere = page(&fixture, &["search", "re:pack_kit", "file:kit.rs"]);
    assert_eq!(elsewhere["hits"][0]["member"], "pack", "{elsewhere}");
    assert_eq!(
        elsewhere["scope"],
        "all (no home hits); use ws:home for local questions"
    );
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
    assert_eq!(found["coverage"][2]["reason"], "no published index");
    assert_eq!(
        found["scope"],
        "home and 1 of 2 other members (no home hits; not searched: upstream); use ws:home for local questions"
    );
    assert_eq!(found["truncated"], true);
    assert!(!fixture.member_cache("upstream").exists());
}

#[test]
fn a_widened_miss_reports_skipped_members_and_one_retry_for_the_whole_workspace() {
    let fixture = Fixture::new();
    fixture.json("engine", &["search", "sym:SharedThing", "in:engine"]);
    let found = page(&fixture, &["search", "re:nowhere_text"]);
    assert_eq!(found["coverage"][1]["reason"], "no published index");
    assert_eq!(found["coverage"][2]["reason"], "no published index");
    assert_eq!(found["absence"], "not_proven");
    let retry = found["retry"].as_str().unwrap();
    assert!(retry.contains("--no-cache"), "{retry}");
    assert!(retry.contains(fixture.config.to_str().unwrap()), "{retry}");
    assert!(
        retry.ends_with("search 'ws:all re:nowhere_text'"),
        "{retry}"
    );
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

#[test]
fn incomplete_home_stays_local_and_retries_the_original_query() {
    let fixture = super::router_recovery_tests::indexed_fixture();
    let prepared = PreparedWorkspace::new(&fixture, &["search", "re:pack_marker -file:vendor/"]);
    let output = search_with_policy_using(
        &prepared.request(),
        &mut SemanticSession::default(),
        |request, command, member, role, map_miss| {
            let mut searched = search_member(request, command, member, role, map_miss)?;
            let Ok(super::super::MemberAnswer::Found(found)) = &mut searched.answer else {
                panic!("expected published answer");
            };
            found.found.coverage["live_read_failures"] = 1.into();
            Ok(searched)
        },
        |_, _| panic!("no owner was replaced"),
    )
    .unwrap();
    let page: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(states(&page), ["engine searched"]);
    assert_eq!(page["coverage"][0]["unsearched_kinds"][0], "read_error");
    assert_eq!(page["absence"], "not_proven");
    let retry = page["retry"].as_str().unwrap();
    assert!(
        retry.ends_with("search 'ws:home re:pack_marker -file:vendor/'"),
        "{retry}"
    );
}

#[test]
fn stateless_expansion_respects_local_paths_and_explicit_selection() {
    let fixture = Fixture::new();
    let run = |query: &str| {
        fixture.json(
            "engine",
            &["--budget", "4000", "--no-cache", "search", query],
        )
    };
    let local = run("re:pack_marker file:lib.rs");
    assert_eq!(states(&local), ["engine searched"]);
    assert!(local["hits"].as_array().unwrap().is_empty());
    let explicit = run("re:pack_marker file:lib.rs ws:all");
    assert_eq!(explicit["hits"][0]["member"], "pack");
    assert!(!explicit["scope"].as_str().unwrap().contains("ws:home"));
    let widened = run("re:pack_marker");
    assert_eq!(widened["hits"][0]["member"], "pack");
    assert!(widened["scope"].as_str().unwrap().contains("ws:home"));
}

#[test]
fn stateless_references_respect_home_paths_even_when_only_a_sibling_uses_the_name() {
    let fixture = Fixture::new();
    for (member, content) in [
        ("engine", "pub fn unrelated() {}\n"),
        ("pack", "pub fn caller() { crate::only_in_pack(); }\n"),
    ] {
        let dir = fixture.root.path().join(member).join("src");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("lib.rs"), content).unwrap();
    }
    for (verb, name) in [("refs", "only_in_pack"), ("search", "refs:only_in_pack")] {
        let run =
            |query: &str| fixture.json("engine", &["--no-cache", "--budget", "4000", verb, query]);
        let local = run(&format!("{name} file:src/lib.rs"));
        assert_eq!(states(&local), ["engine searched"]);
        assert!(local["hits"].as_array().unwrap().is_empty(), "{local}");
        let explicit = run(&format!("{name} file:src/lib.rs ws:all"));
        assert_eq!(explicit["hits"][0]["member"], "pack", "{explicit}");
        let widened = run(name);
        assert_eq!(widened["hits"][0]["member"], "pack", "{widened}");
    }
}

#[test]
fn explicit_expansion_keeps_missing_members_in_the_retry() {
    let fixture = Fixture::new();
    std::fs::rename(
        fixture.root.path().join("upstream"),
        fixture.root.path().join("offline"),
    )
    .unwrap();
    let widened = fixture.json(
        "engine",
        &["--budget", "4000", "--no-cache", "search", "re:missing"],
    );
    assert!(
        widened["scope"]
            .as_str()
            .unwrap()
            .contains("not searched: upstream"),
        "{widened}"
    );
    for mode in ["--no-cache", "--no-sem"] {
        let page = fixture.json(
            "engine",
            &["--budget", "4000", mode, "search", "re:missing ws:all"],
        );
        assert_eq!(page["absence"], "not_proven", "{page}");
        assert_eq!(page["coverage"][2]["state"], "unavailable", "{page}");
        let retry = page["retry"].as_str().unwrap();
        assert!(retry.ends_with("search 're:missing ws:all'"), "{retry}");
        assert!(!retry.contains("ws:home"), "{retry}");
        let lines = fixture
            .run(
                "engine",
                &["--format", "lines", mode, "search", "re:missing ws:all"],
            )
            .unwrap();
        assert!(lines.contains("upstream unavailable"), "{lines}");
        assert!(lines.contains("absence=not_proven"), "{lines}");
        assert!(lines.contains("search 're:missing ws:all'"), "{lines}");
    }
}
