//! Directory shape (`AGENTS.md` §Code organization): at most 50 files directly
//! in one directory and depth at most 7 levels below a crate or repo root.

use std::collections::BTreeMap;
use tp_standards::repo_files::{all_files, repo_files, report};

const FILE_CEILING: usize = 50;
const DEPTH_CEILING: usize = 7;

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or(".", |(dir, _)| dir)
}

#[test]
fn every_directory_is_within_the_file_ceiling() {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for path in repo_files() {
        *counts.entry(parent(path)).or_default() += 1;
    }
    let failures: Vec<String> = counts
        .into_iter()
        .filter(|(_, count)| *count > FILE_CEILING)
        .map(|(dir, count)| {
            format!(
                "{dir}/: {count} files > {FILE_CEILING} (split by topic into subdirectories; AGENTS.md)"
            )
        })
        .collect();
    report("tree::file_ceiling", &failures);
}

#[test]
fn every_directory_is_within_the_depth_ceiling() {
    let mut failures = Vec::new();
    for path in repo_files() {
        let dirs: Vec<&str> = parent(path).split('/').filter(|d| *d != ".").collect();
        let crate_prefix_len = if dirs.first() == Some(&"crates")
            && dirs
                .get(1)
                .is_some_and(|member| all_files().contains(&format!("crates/{member}/Cargo.toml")))
        {
            2
        } else {
            0
        };
        let depth = dirs.len().saturating_sub(crate_prefix_len);
        if depth > DEPTH_CEILING {
            failures.push(format!(
                "{path}: depth {depth} > {DEPTH_CEILING} (flatten nested directories; AGENTS.md)"
            ));
        }
    }
    failures.dedup();
    report("tree::depth_ceiling", &failures);
}
