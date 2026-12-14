//! Source-file line limits (`AGENTS.md` §Code organization):
//! 1,000-line hard ceiling across all source files; per-crate shrink-only
//! debt ratchet for Rust files over the 300-line target.

use std::collections::BTreeMap;
use tp_standards::repo_files::{
    crate_of, crate_rust_files, line_count, ratchet_counts, read, repo_files, report,
};

const HARD_CEILING: usize = 1000;
const SOFT_TARGET: usize = 300;
const SOURCE_EXTENSIONS: &[&str] = &["rs", "py", "sh", "js", "ts", "mjs"];

/// Shrink-only count of Rust files over 300 lines per crate; lower as files split.
const OVER_300_DEBT: &[(&str, usize)] = &[
    (".", 50),
    ("crates/tp-board", 7),
    ("crates/tp-board-domain", 3),
    ("crates/tp-board-store", 24),
    ("crates/tp-board-web", 3),
    ("crates/tp-extract", 4),
    ("crates/tp-history", 1),
    ("crates/tp-index", 45),
    ("crates/tp-runtime", 5),
    ("crates/tp-semantic", 6),
];

#[test]
fn every_source_file_is_within_the_hard_line_ceiling() {
    let mut failures = Vec::new();
    for path in repo_files() {
        let ext = path.rsplit_once('.').map_or("", |(_, ext)| ext);
        if !SOURCE_EXTENSIONS.contains(&ext) {
            continue;
        }
        let lines = line_count(&read(path));
        if lines > HARD_CEILING {
            failures.push(format!(
                "{path}: {lines} lines > {HARD_CEILING} (split by topic into xyz.rs + xyz/; AGENTS.md)"
            ));
        }
    }
    report("lines::hard_ceiling", &failures);
}

#[test]
fn rust_files_over_300_lines_only_shrink() {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for path in crate_rust_files() {
        if line_count(&read(path)) > SOFT_TARGET
            && let Some(krate) = crate_of(path)
        {
            *counts.entry(krate).or_default() += 1;
        }
    }
    let failures = ratchet_counts(
        &counts,
        OVER_300_DEBT,
        "Rust files over 300 lines",
        "split new/grown files below 300 lines; AGENTS.md",
    );
    report("lines::soft_target_300", &failures);
}
