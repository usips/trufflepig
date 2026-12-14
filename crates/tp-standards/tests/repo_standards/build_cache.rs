//! Build-cache and test-graph hygiene (`rust-standards` rules 13, 18, 23):
//! preserve cross-worktree `sccache` sharing, keep dev/test rlibs unified,
//! ban production `test-support` features, and prevent `CARGO_MANIFEST_DIR`
//! baking or cross-crate `include_str!`/`include_bytes!`.

use std::collections::BTreeSet;
use tp_standards::repo_files::{all_files, crate_rust_files, read, report};

const WORKSPACE_MANIFEST: &str = "Cargo.toml";
const CARGO_CONFIG: &str = ".cargo/config.toml";
const SELF_PATH: &str = "crates/tp-standards/tests/repo_standards/build_cache.rs";

fn workspace_package_names() -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut manifests = vec![WORKSPACE_MANIFEST.to_owned()];
    manifests.extend(
        all_files()
            .iter()
            .filter(|p| p.starts_with("crates/") && p.ends_with("/Cargo.toml"))
            .cloned(),
    );
    for path in manifests {
        let mut in_package = false;
        for raw in read(&path).lines() {
            let line = raw.split_once('#').map_or(raw, |(c, _)| c).trim();
            if line.starts_with('[') {
                in_package = line == "[package]";
                continue;
            }
            if in_package
                && let Some(rest) = line.strip_prefix("name")
                && let Some(rhs) = rest.trim_start().strip_prefix('=')
            {
                let name = rhs.trim().trim_matches('"');
                if !name.is_empty() {
                    names.insert(name.to_owned());
                    break;
                }
            }
        }
    }
    names
}

#[test]
fn cargo_config_never_overrides_host_toolchain_or_cache() {
    let mut failures = Vec::new();
    if all_files().contains(CARGO_CONFIG) {
        for (index, raw) in read(CARGO_CONFIG).lines().enumerate() {
            let line = raw.split_once('#').map_or(raw, |(c, _)| c).trim();
            for key in ["rustflags", "target-dir", "rustc-wrapper"] {
                if line.starts_with(key) && line[key.len()..].trim_start().starts_with('=') {
                    failures.push(format!(
                        "{CARGO_CONFIG}:{}: `{key}` in repo config breaks plain cargo install and cross-worktree sccache (AGENTS.md)",
                        index + 1
                    ));
                }
            }
        }
    }
    report("build_cache::cargo_config", &failures);
}

#[test]
fn workspace_profiles_never_split_dev_and_test_rlibs() {
    let packages = workspace_package_names();
    let mut failures = Vec::new();
    for (index, raw) in read(WORKSPACE_MANIFEST).lines().enumerate() {
        let line = raw.split_once('#').map_or(raw, |(c, _)| c).trim();
        if line.starts_with("[profile.test.package.") {
            failures.push(format!(
                "{WORKSPACE_MANIFEST}:{}: `[profile.test.package.*]` splits dev and test rlibs (use `[profile.dev.package.*]`; rust-standards rule 23)",
                index + 1
            ));
            continue;
        }
        if let Some(rest) = line.strip_prefix("[profile.")
            && let Some((_, pkg_part)) = rest.split_once(".package.")
        {
            let pkg = pkg_part
                .trim_end_matches(']')
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            if pkg != "*" && !packages.contains(pkg) {
                failures.push(format!(
                    "{WORKSPACE_MANIFEST}:{}: profile override names unknown package `{pkg}`",
                    index + 1
                ));
            }
        }
    }
    report("build_cache::profiles", &failures);
}

#[test]
fn production_crates_declare_no_test_support_feature() {
    let mut failures = Vec::new();
    for path in all_files().iter().filter(|p| {
        *p == WORKSPACE_MANIFEST || (p.starts_with("crates/") && p.ends_with("/Cargo.toml"))
    }) {
        let mut in_features = false;
        for (index, raw) in read(path).lines().enumerate() {
            let line = raw.split_once('#').map_or(raw, |(c, _)| c).trim();
            if line.starts_with('[') {
                in_features = line == "[features]";
                continue;
            }
            if in_features
                && line.starts_with("test-support")
                && line["test-support".len()..].trim_start().starts_with('=')
            {
                failures.push(format!(
                    "{path}:{}: `test-support` feature doubles the Cargo test graph (put shared helpers in dev-only `tp-test-support`; rust-standards rule 18)",
                    index + 1
                ));
            }
        }
    }
    report("build_cache::test_support_feature", &failures);
}

/// Pinned semantic model manifests embedded directly into `tp-semantic`
/// (`docs/semantic-contract.md`); changes intentionally alter `content_key`.
const ALLOWED_MODEL_INCLUDES: &[(&str, &str)] = &[
    (
        "crates/tp-semantic/src/content_identity.rs",
        "../../../evaluation/semantic_gate/model.json",
    ),
    (
        "crates/tp-semantic/src/inference/provider.rs",
        "../../../../evaluation/semantic_gate/model.json",
    ),
    (
        "crates/tp-semantic/src/inference/provider.rs",
        "../../../../evaluation/semantic_gate/reranker.json",
    ),
];

fn cross_crate_include_violations(path: &str, text: &str) -> Vec<String> {
    let Some(rest) = path.strip_prefix("crates/") else {
        return Vec::new();
    };
    let Some((_, within_crate)) = rest.split_once('/') else {
        return Vec::new();
    };
    let file_depth = within_crate.matches('/').count();
    let mut failures = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.split_once("//").map_or(raw, |(c, _)| c);
        for macro_name in ["include_str!(", "include_bytes!("] {
            let Some((_, after)) = line.split_once(macro_name) else {
                continue;
            };
            let Some(after_quote) = after.trim_start().strip_prefix('"') else {
                continue;
            };
            let Some((rel, _)) = after_quote.split_once('"') else {
                continue;
            };
            if ALLOWED_MODEL_INCLUDES.contains(&(path, rel)) {
                continue;
            }
            let mut depth = file_depth as isize;
            for seg in rel.split('/') {
                match seg {
                    "" | "." => {}
                    ".." => depth -= 1,
                    _ => depth += 1,
                }
                if depth < 0 {
                    failures.push(format!(
                        "{path}:{}: `{macro_name}\"{rel}\")` escapes its crate root (resolve at runtime via `tp_test_support::repo_root()`; rust-standards rule 23)",
                        index + 1
                    ));
                    break;
                }
            }
        }
    }
    failures
}

#[test]
fn rust_sources_never_bake_manifest_dir_or_escape_crate_includes() {
    let mut failures = Vec::new();
    for path in crate_rust_files() {
        if path == SELF_PATH || path.ends_with("/build.rs") || path == "build.rs" {
            continue;
        }
        let text = read(path);
        for (index, raw) in text.lines().enumerate() {
            let line = raw.split_once("//").map_or(raw, |(c, _)| c);
            if line.contains("env!(\"CARGO_MANIFEST_DIR\")") {
                failures.push(format!(
                    "{path}:{}: `env!(\"CARGO_MANIFEST_DIR\")` busts cross-worktree sccache (use runtime `tp_test_support::repo_root()`; rust-standards rule 23)",
                    index + 1
                ));
            }
        }
        failures.extend(cross_crate_include_violations(path, &text));
    }
    report("build_cache::source_hygiene", &failures);
}
