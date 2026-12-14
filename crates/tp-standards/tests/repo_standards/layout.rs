//! Rust module and unit-test layout (`AGENTS.md` §Code organization):
//! `xyz.rs` + `xyz/`, never `mod.rs`; no `#[path]`; `#[test]` inside `cfg(test)`
//! or integration tests; no new `*_tests.rs` files outside `tests/`.

use tp_standards::repo_files::{Found, crate_rust_files, ratchet, read, report};

/// Legacy `*_tests.rs` files outside `tests/`; retired into `xyz/tests.rs` in P98.4.
const GRANDFATHERED_STAR_TESTS: &[&str] = &[
    "crates/tp-board/src/board_transport/board_grammar/board_operation_parser/board_read_parser/done_grammar_tests.rs",
    "crates/tp-extract/src/resolution_tests.rs",
    "crates/tp-history/src/command_tests.rs",
    "crates/tp-history/src/history_worker/replaced_executable_tests.rs",
    "crates/tp-index/src/search/navigation/xfcp_tests.rs",
    "crates/tp-index/src/store/incremental_tests.rs",
    "crates/tp-index/src/store/inheritance_cache_tests.rs",
    "crates/tp-index/src/store/php_resolver/chain_projection_tests.rs",
    "crates/tp-index/src/store/publication_tests.rs",
    "crates/tp-index/src/store/seed/seed_deadline_tests.rs",
    "crates/tp-index/src/store/seed/seed_memo_tests.rs",
    "crates/tp-index/src/store/seed_tests.rs",
    "src/cli/dispatch/cache_read_tests.rs",
    "src/cli/dispatch/cache_recovery_tests.rs",
    "src/cli/emission_tests.rs",
    "src/cli/workspace_emission_tests.rs",
    "src/workspace/result_cache/deadline_tests.rs",
    "src/workspace/result_cache/progress_refresh_tests.rs",
];

#[test]
fn no_module_is_a_mod_rs_or_uses_path_attr() {
    let mut failures = Vec::new();
    for path in crate_rust_files() {
        if path.ends_with("/mod.rs") {
            failures.push(format!(
                "{path}: uses mod.rs (move to xyz.rs beside xyz/; AGENTS.md)"
            ));
        }
        for (index, line) in read(path).lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("#[path") {
                failures.push(format!(
                    "{path}:{}: uses #[path] (move module where its path says; AGENTS.md)",
                    index + 1
                ));
            }
        }
    }
    report("layout::modules", &failures);
}

#[test]
fn unit_tests_do_not_add_star_tests_files() {
    let mut found = Found::new();
    for path in crate_rust_files() {
        if path.ends_with("_tests.rs") && !path.contains("/tests/") && !path.starts_with("tests/") {
            found.insert(path.clone(), format!("{path}: uses *_tests.rs naming"));
        }
    }
    let failures = ratchet(
        &found,
        GRANDFATHERED_STAR_TESTS,
        "keep unit tests inline or in xyz/tests.rs; AGENTS.md",
    );
    report("layout::star_tests", &failures);
}

fn is_test_only_file(path: &str) -> bool {
    path.contains("/tests/")
        || path.contains("_tests/")
        || path.starts_with("tests/")
        || path.ends_with("/tests.rs")
        || path.ends_with("_tests.rs")
        || path.ends_with("/test_fixture.rs")
        || path.ends_with("/board_test_support.rs")
        || path.ends_with("/history_drills.rs")
        || path == "crates/tp-core/src/coded_error/text_match_guard.rs"
}

fn opens_cfg_test(trimmed: &str) -> bool {
    trimmed.contains("cfg(test)")
        || (trimmed.starts_with("#[cfg(")
            && (trimmed.contains("(test,") || trimmed.contains(", test)")))
}

#[test]
fn unit_tests_in_production_files_sit_inside_cfg_test() {
    let mut failures = Vec::new();
    for path in crate_rust_files() {
        if is_test_only_file(path) || path.ends_with("/build.rs") {
            continue;
        }
        let text = read(path);
        let mut saw_cfg_test = false;
        for (index, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if opens_cfg_test(trimmed) {
                saw_cfg_test = true;
            }
            if trimmed == "#[test]" && !saw_cfg_test {
                failures.push(format!(
                    "{path}:{}: #[test] outside #[cfg(test)] module (place unit tests in #[cfg(test)] mod tests; rust-standards)",
                    index + 1
                ));
            }
        }
    }
    report("layout::cfg_test", &failures);
}
