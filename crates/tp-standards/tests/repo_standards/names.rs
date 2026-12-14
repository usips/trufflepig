//! File naming (`AGENTS.md` §Code organization, `rust-standards` §Names):
//! production Rust basenames are unique within each crate and no file uses
//! a drawer name (`util`, `utils`, `helper`, `helpers`, `common`, `misc`, `types`, `shared`).

use std::collections::BTreeMap;
use tp_standards::repo_files::{CODE_CRATES, repo_files, report};

const DRAWERS: &[&str] = &[
    "util", "utils", "helper", "helpers", "common", "misc", "types", "shared",
];

fn is_production_rust(path: &str) -> bool {
    path.ends_with(".rs")
        && !path.contains("/tests/")
        && !path.ends_with("/tests.rs")
        && !path.ends_with("_tests.rs")
        && !path.ends_with("/mod.rs")
}

fn stem(path: &str) -> &str {
    let base = path.rsplit_once('/').map_or(path, |(_, base)| base);
    base.split_once('.').map_or(base, |(stem, _)| stem)
}

fn src_prefix(krate: &str) -> String {
    if krate == "." {
        "src/".to_owned()
    } else {
        format!("{krate}/src/")
    }
}

#[test]
fn every_production_basename_is_unique_and_non_drawer() {
    let mut failures = Vec::new();
    for &krate in CODE_CRATES {
        let prefix = src_prefix(krate);
        let entry_points = [format!("{prefix}lib.rs"), format!("{prefix}main.rs")];
        let mut by_basename: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for path in repo_files().filter(|path| path.starts_with(&prefix)) {
            if is_production_rust(path) {
                let base = path.rsplit_once('/').map_or(path.as_str(), |(_, b)| b);
                by_basename.entry(base).or_default().push(path);
            }
            if !path.ends_with(".rs") {
                continue;
            }
            let name = stem(path);
            let is_entry = matches!(name, "lib" | "main") && entry_points.contains(path);
            if DRAWERS.contains(&name) || (matches!(name, "lib" | "main") && !is_entry) {
                failures.push(format!(
                    "{path}: drawer filename `{name}` (name by what the file owns; AGENTS.md)"
                ));
            }
        }
        for (base, paths) in by_basename.into_iter().filter(|(_, p)| p.len() > 1) {
            failures.push(format!(
                "{krate}: duplicate production basename `{base}` shared by {} (qualify with owning noun; AGENTS.md)",
                paths.join(", ")
            ));
        }
    }
    report("names", &failures);
}
