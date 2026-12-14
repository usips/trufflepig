//! Lint-suppression ratchet (`AGENTS.md` §Code organization, `rust-standards` §Enforcement):
//! no new `#[allow(...)]` attributes and shrink-only per-crate counts for
//! legacy `#[allow(...)]` and `#[expect(..., reason = "debt: ...")]` markers.

use regex::Regex;
use std::collections::BTreeMap;
use tp_standards::repo_files::{crate_of, crate_rust_files, ratchet_counts, read, report};

const SELF_PATH: &str = "crates/tp-standards/tests/repo_standards/debt.rs";

/// Legacy `#[allow(...)]` counts per crate; retired to zero in P98.4.
const ALLOW_DEBT: &[(&str, usize)] = &[];

/// Per-crate `debt:` expectation counts; only shrinks as debt is retired.
const EXPECT_DEBT: &[(&str, usize)] = &[
    (".", 3),
    ("crates/tp-board", 17),
    ("crates/tp-board-domain", 3),
    ("crates/tp-board-store", 49),
    ("crates/tp-board-web", 3),
    ("crates/tp-extract", 3),
    ("crates/tp-history", 5),
    ("crates/tp-index", 8),
    ("crates/tp-semantic", 1),
];

#[test]
fn lint_allow_attributes_only_shrink() {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for path in crate_rust_files() {
        if path == SELF_PATH {
            continue;
        }
        let Some(krate) = crate_of(path) else {
            continue;
        };
        for raw in read(path).lines() {
            let code = raw.split_once("//").map_or(raw, |(c, _)| c);
            if code.contains("#[allow(") || code.contains("#![allow(") {
                *counts.entry(krate).or_default() += 1;
            }
        }
    }
    let failures = ratchet_counts(
        &counts,
        ALLOW_DEBT,
        "#[allow(...)] attributes",
        "use #[expect(lint, reason = \"...\")] instead of #[allow]; AGENTS.md",
    );
    report("debt::allow", &failures);
}

#[test]
fn debt_expectation_counts_only_shrink() {
    let pattern = Regex::new(r"(?s)#!?\[expect\([^\]]*debt:").expect("debt expect regex");
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for path in crate_rust_files() {
        if path == SELF_PATH {
            continue;
        }
        let Some(krate) = crate_of(path) else {
            continue;
        };
        let stripped = read(path)
            .lines()
            .map(|raw| raw.split_once("//").map_or(raw, |(code, _)| code))
            .collect::<Vec<_>>()
            .join("\n");
        let hits = pattern.find_iter(&stripped).count();
        if hits > 0 {
            *counts.entry(krate).or_default() += hits;
        }
    }
    let failures = ratchet_counts(
        &counts,
        EXPECT_DEBT,
        "debt: expectations",
        "fix the underlying lint instead of adding a debt expectation; rust-standards",
    );
    report("debt::expect", &failures);
}
