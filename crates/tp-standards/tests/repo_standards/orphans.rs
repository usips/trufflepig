//! Orphan Rust source gate (`rust-standards` §Modules):
//! every tracked `.rs` file in every workspace crate must be reachable by a
//! `mod <name>;` chain from a Cargo target (`lib.rs`, `main.rs`, `build.rs`,
//! `tests/*.rs`, `examples/*.rs`, `benches/*.rs`). Zero allow-list.

use regex::Regex;
use std::collections::BTreeSet;
use std::sync::OnceLock;
use tp_standards::repo_files::{CODE_CRATES, crate_rust_files, read, report};

fn mod_decl_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;")
            .expect("mod declaration regex")
    })
}

fn is_multi_target_entry(rel: &str) -> bool {
    for prefix in ["tests/", "examples/", "benches/", "src/bin/"] {
        if let Some(rest) = rel.strip_prefix(prefix) {
            if !rest.contains('/') {
                return true;
            }
            if let Some((_, tail)) = rest.split_once('/')
                && tail == "main.rs"
            {
                return true;
            }
        }
    }
    false
}

fn is_target_root(path: &str) -> bool {
    if matches!(path, "src/lib.rs" | "src/main.rs" | "build.rs") || is_multi_target_entry(path) {
        return true;
    }
    for &krate in CODE_CRATES {
        if krate == "." {
            continue;
        }
        let Some(rel) = path.strip_prefix(&format!("{krate}/")) else {
            continue;
        };
        if matches!(rel, "src/lib.rs" | "src/main.rs" | "build.rs") || is_multi_target_entry(rel) {
            return true;
        }
    }
    false
}

/// Directory where `mod <child>;` declared inside `file` looks for `<child>.rs`.
fn child_dir(file: &str) -> String {
    if file.ends_with("/lib.rs") || file.ends_with("/main.rs") || file.ends_with("/mod.rs") {
        return file.rsplit_once('/').map_or("", |(d, _)| d).to_owned();
    }
    file.trim_end_matches(".rs").to_owned()
}

fn strip_line_comments(source: &str) -> String {
    source
        .lines()
        .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn every_rust_file_is_reached_from_a_cargo_target() {
    let all_rs: BTreeSet<String> = crate_rust_files().cloned().collect();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut stack: Vec<String> = all_rs
        .iter()
        .filter(|path| is_target_root(path))
        .cloned()
        .collect();

    while let Some(file) = stack.pop() {
        if !visited.insert(file.clone()) {
            continue;
        }
        let base_dir = child_dir(&file);
        let code = strip_line_comments(&read(&file));
        for caps in mod_decl_regex().captures_iter(&code) {
            let name = &caps[1];
            let direct = if base_dir.is_empty() {
                format!("{name}.rs")
            } else {
                format!("{base_dir}/{name}.rs")
            };
            let nested = if base_dir.is_empty() {
                format!("{name}/mod.rs")
            } else {
                format!("{base_dir}/{name}/mod.rs")
            };
            // Inline nested `mod child { mod grandchild; }` resolves relative to
            // the enclosing parent's directory or `<parent>/<child>/`.
            let parent_dir = file.rsplit_once('/').map_or("", |(d, _)| d);
            let sibling = if parent_dir.is_empty() {
                format!("{name}.rs")
            } else {
                format!("{parent_dir}/{name}.rs")
            };
            for candidate in [direct, nested, sibling] {
                if all_rs.contains(&candidate) && !visited.contains(&candidate) {
                    stack.push(candidate);
                }
            }
        }
        // Also walk inline `mod block_name { mod leaf; }` one level deep.
        for block_name in inline_mod_blocks(&code) {
            let dir = if base_dir.is_empty() {
                block_name
            } else {
                format!("{base_dir}/{block_name}")
            };
            for caps in mod_decl_regex().captures_iter(&code) {
                let candidate = format!("{dir}/{}.rs", &caps[1]);
                if all_rs.contains(&candidate) && !visited.contains(&candidate) {
                    stack.push(candidate);
                }
            }
        }
    }

    let failures: Vec<String> = all_rs
        .difference(&visited)
        .map(|orphan| {
            format!(
                "{orphan}: orphan .rs file not reached from any Cargo target (wire via `mod` or delete; rust-standards)"
            )
        })
        .collect();
    report("orphans", &failures);
}

fn inline_mod_blocks(code: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{")
            .expect("inline mod regex")
    });
    re.captures_iter(code).map(|c| c[1].to_owned()).collect()
}
