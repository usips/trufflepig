//! Anonymous tuple type gate (`rust-standards` rule 20):
//! refuses same-primitive pairs `(u32, u32)` and tuples of 3+ elements in type
//! position. A line (or line above it) carrying `tuple-ok: <reason>` is excused.

use regex::Regex;
use std::collections::BTreeMap;
use std::sync::OnceLock;
use tp_standards::repo_files::{crate_rust_files, read, report};

struct TupleDebt {
    path: &'static str,
    count: usize,
}

#[rustfmt::skip]
const GRANDFATHERED: &[TupleDebt] = &[
    TupleDebt { path: "crates/tp-board/src/board_git/commit_ingest/commit_scanner/passes.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/board_git/commit_trailers/trailer_records.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/board_git/review_packet/tests/review_diff.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/board_render/render_task.rs", count: 3 },
    TupleDebt { path: "crates/tp-board/src/board_transport/feedback_outbox/tests/stored_feedback_upgrade_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/board_web/reader_pool.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/board_web/web_endpoint/tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_authority/authority_writes.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_database/tests/schema_eleven_tests.rs", count: 2 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_database/tests/schema_ten_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_database/tests/schema_thirteen_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_database/tests/schema_twelve_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_queries/board_commits.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_queries/board_reads/entry_reference_reads/reminder_reads.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_queries/board_reads/task_lineage.rs", count: 2 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_queries/claim_evidence.rs", count: 2 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_queries/collection_reads/tests/entry_commit_page_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_queries/collection_reads/tests/entry_page_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_queries/worker_reads.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/board_receipts.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/entry_writes.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/entry_writes/commit_link_authority.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/entry_writes/commit_link_writes/tests.rs", count: 2 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/entry_writes/tests/commit_unlink_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/entry_writes/tests/manual_link_receipt_tests.rs", count: 2 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/plan_lifecycle/tests.rs", count: 2 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/plan_writes.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/plan_writes/plan_revision_storage.rs", count: 2 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/progress_evidence/validation.rs", count: 4 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/task_claims/tests/claim_assignment_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/task_claims/tests/claim_delegation_tests.rs", count: 2 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/task_claims/tests/worker_lifecycle_tests.rs", count: 2 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/task_claims/worker_lifecycle.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/task_transfers.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/task_transfers/tests.rs", count: 2 },
    TupleDebt { path: "crates/tp-board/src/local_board/board_writes/task_writes.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/local_board/mutation_dispatch/tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-board/src/tests/manual_link_acceptance.rs", count: 1 },
    TupleDebt { path: "crates/tp-core/src/coded_error.rs", count: 1 },
    TupleDebt { path: "crates/tp-core/src/daemon_transport/tests/reply_timeout_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-extract/src/binding_index.rs", count: 1 },
    TupleDebt { path: "crates/tp-extract/src/dreammaker.rs", count: 1 },
    TupleDebt { path: "crates/tp-extract/src/dreammaker/dm_declarations.rs", count: 1 },
    TupleDebt { path: "crates/tp-extract/src/php/php_references.rs", count: 1 },
    TupleDebt { path: "crates/tp-history/src/blame.rs", count: 1 },
    TupleDebt { path: "crates/tp-history/src/blame/tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-history/src/commands/change_entries.rs", count: 1 },
    TupleDebt { path: "crates/tp-history/src/source_diff/correspondence.rs", count: 2 },
    TupleDebt { path: "crates/tp-history/src/storage.rs", count: 2 },
    TupleDebt { path: "crates/tp-history/src/tests/published_afterspan_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-history/src/working_tree.rs", count: 1 },
    TupleDebt { path: "crates/tp-history/src/working_tree/tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/results/result_set_store.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/results/result_set_store/tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/results/tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/search/current_candidate_reads/tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/search/declarations.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/search/navigation/xfcp_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/search/semantic_lane/tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/search/snippets.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/search/tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/semantic_preparation.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/semantic_preparation/preparation_snapshot.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/source.rs", count: 2 },
    TupleDebt { path: "crates/tp-index/src/store/incremental_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/index_checkpoint.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/index_checkpoint/checkpoint_scan.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/index_checkpoint/tests.rs", count: 2 },
    TupleDebt { path: "crates/tp-index/src/store/inheritance/ordered_chains/tests.rs", count: 2 },
    TupleDebt { path: "crates/tp-index/src/store/inheritance_cache_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/live_index/tests.rs", count: 2 },
    TupleDebt { path: "crates/tp-index/src/store/php_resolver/chain_projection_tests/fixture.rs", count: 2 },
    TupleDebt { path: "crates/tp-index/src/store/php_resolver/php_names/tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/php_resolver/php_parents.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/php_resolver/tests.rs", count: 2 },
    TupleDebt { path: "crates/tp-index/src/store/php_resolver/xenforo.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/php_resolver/xenforo/chain_adapter/chain_facts.rs", count: 4 },
    TupleDebt { path: "crates/tp-index/src/store/php_resolver/xenforo/chain_adapter/registration_lookup.rs", count: 3 },
    TupleDebt { path: "crates/tp-index/src/store/php_resolver/xenforo/manifest.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/publication_tests.rs", count: 3 },
    TupleDebt { path: "crates/tp-index/src/store/publish/definition_matching.rs", count: 5 },
    TupleDebt { path: "crates/tp-index/src/store/publish/diff_writes.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/publish/observation_journal.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/regions/tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/scan.rs", count: 2 },
    TupleDebt { path: "crates/tp-index/src/store/scan/tree_observation.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/seed_tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-index/src/store/tests.rs", count: 1 },
    TupleDebt { path: "crates/tp-semantic/src/embedding_cache.rs", count: 1 },
    TupleDebt { path: "crates/tp-semantic/src/inference/batch.rs", count: 1 },
    TupleDebt { path: "crates/tp-semantic/src/worker/admission.rs", count: 1 },
    TupleDebt { path: "src/cli/root_daemon/tests.rs", count: 1 },
    TupleDebt { path: "src/cli/tests/standalone_parent_tests.rs", count: 1 },
    TupleDebt { path: "src/daemon/server.rs", count: 1 },
    TupleDebt { path: "src/daemon/server/admission_refusal.rs", count: 1 },
    TupleDebt { path: "src/daemon/server/tests/cross_root_admission_tests.rs", count: 2 },
    TupleDebt { path: "src/diagnostics/sessions/tests.rs", count: 1 },
    TupleDebt { path: "src/workspace.rs", count: 1 },
    TupleDebt { path: "src/workspace/home_index/parent_show.rs", count: 3 },
    TupleDebt { path: "src/workspace/home_index/worktree_divergence.rs", count: 1 },
    TupleDebt { path: "src/workspace/home_index/worktree_divergence/tests.rs", count: 1 },
    TupleDebt { path: "src/workspace/home_index/worktree_reads.rs", count: 1 },
    TupleDebt { path: "src/workspace/owner_navigation.rs", count: 1 },
    TupleDebt { path: "src/workspace/result_cache.rs", count: 1 },
    TupleDebt { path: "src/workspace/worktree_cache/tests.rs", count: 1 },
    TupleDebt { path: "tests/current_path_cli/process_fixture.rs", count: 3 },
];

const SELF_PATH: &str = "crates/tp-standards/tests/repo_standards/tuples.rs";

struct Patterns {
    pair: Regex,
    tuple: Regex,
    fn_params: Regex,
    generic: Regex,
    excuse: Regex,
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let primitives = [
            "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize",
            "f32", "f64",
        ];
        let pairs: Vec<String> = primitives.iter().map(|p| format!("{p}, *{p}")).collect();
        let element = r"[A-Za-z_&][A-Za-z0-9_:<>&'\[\]; ]*";
        let cue = r"(?:: |-> |<|<[A-Za-z0-9_:&' ]*, |(?:pub(?:\([a-z:]+\))? )?type [A-Za-z_]+ = )";
        Patterns {
            pair: Regex::new(&format!(r"\((?:{})\)", pairs.join("|"))).expect("pair regex"),
            tuple: Regex::new(&format!(r"{cue}\((?:{element}, ){{2,}}{element}\)")).expect("tuple"),
            fn_params: Regex::new(r"(?:Fn|FnMut|FnOnce|fn)\([^(),]*,[^(),]*\)").expect("fn regex"),
            generic: Regex::new(r"<[^<>()]*>").expect("generic regex"),
            excuse: Regex::new(r"tuple-ok: [A-Za-z]").expect("excuse regex"),
        }
    })
}

fn tuple_types(source: &str) -> Vec<String> {
    let p = patterns();
    let mut hits = Vec::new();
    let mut previous = "";
    for (index, raw) in source.lines().enumerate() {
        let excused = p.excuse.is_match(raw) || p.excuse.is_match(previous);
        previous = raw;
        if excused {
            continue;
        }
        let code = raw.split_once("//").map_or(raw, |(code, _)| code);
        let code = p.fn_params.replace_all(code, "");
        let hit = p.pair.is_match(&code) || {
            let mut collapsed = code.into_owned();
            loop {
                let next = p.generic.replace_all(&collapsed, "_").into_owned();
                if next == collapsed {
                    break;
                }
                collapsed = next;
            }
            p.tuple.is_match(&collapsed)
        };
        if hit {
            hits.push(format!("{}: {}", index + 1, raw.trim()));
        }
    }
    hits
}

#[test]
fn no_anonymous_tuple_types() {
    let mut found: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for path in crate_rust_files() {
        if path == SELF_PATH {
            continue;
        }
        let hits = tuple_types(&read(path));
        if !hits.is_empty() {
            found.insert(path, hits);
        }
    }
    let listed: BTreeMap<&str, usize> = GRANDFATHERED
        .iter()
        .map(|debt| (debt.path, debt.count))
        .collect();
    let fix = "name a struct, or excuse the line with `tuple-ok: <reason>`; rust-standards rule 20";
    let mut failures = Vec::new();
    for (path, hits) in &found {
        let count = hits.len();
        match listed.get(path) {
            Some(&allowed) if count == allowed => {}
            Some(&allowed) if count < allowed => failures.push(format!(
                "{path}: {count} tuple types, row says {allowed} (lower the row to {count})"
            )),
            allowed => {
                let allowed = allowed.copied().unwrap_or(0);
                failures.push(format!(
                    "{path}: {count} tuple types, {allowed} allowed ({fix})\n  {}",
                    hits.join("\n  ")
                ));
            }
        }
    }
    for path in listed.keys().filter(|path| !found.contains_key(*path)) {
        failures.push(format!(
            "{path}: stale debt row, no tuple types remain (delete the row)"
        ));
    }
    report("tuples", &failures);
}

#[test]
fn tuple_pattern_refuses_anonymous_tuples_and_allows_excuses() {
    let refused = [
        "    span: (u32, u32),",
        "fn range() -> (usize, usize) {",
        "type Row = (String, u64, bool);",
        "    rows: Vec<(String, u16, usize)>,",
    ];
    let allowed = [
        "    pair: (GitOid, PathBuf),",
        "let key = (a, b, c);",
        "    matcher: Box<dyn Fn(u32, u32) -> bool>,",
        "    span: (u32, u32), // tuple-ok: SQLite row destructuring",
    ];
    for line in refused {
        assert_eq!(tuple_types(line).len(), 1, "should refuse: {line}");
    }
    for line in allowed {
        assert!(tuple_types(line).is_empty(), "should allow: {line}");
    }
}
