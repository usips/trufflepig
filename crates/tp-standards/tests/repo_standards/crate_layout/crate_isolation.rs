//! Crate-boundary isolation gates: optional `tp-semantic`, pure zero-I/O
//! domain/kernel crates, and `tiktoken-rs` isolation.

use super::{WORKSPACE_MANIFEST, normal_dependencies, workspace_members};
use tp_standards::repo_files::{read, report};

#[test]
fn optional_semantic_crate_stays_off_default_dependencies() {
    let root_manifest = read(WORKSPACE_MANIFEST);
    let members = workspace_members(&root_manifest);
    let mut manifests = vec![WORKSPACE_MANIFEST.to_owned()];
    manifests.extend(members.iter().map(|m| format!("{m}/Cargo.toml")));

    let mut failures = Vec::new();
    for path in &manifests {
        let text = read(path);
        let mut in_deps = false;
        for raw in text.lines() {
            let line = raw.split_once('#').map_or(raw, |(code, _)| code).trim();
            if line.starts_with('[') {
                in_deps = line == "[dependencies]";
                continue;
            }
            if in_deps
                && let Some((lhs, rhs)) = line.split_once('=')
                && lhs.trim().trim_end_matches(".workspace").trim() == "tp-semantic"
                && !rhs.contains("optional = true")
            {
                failures.push(format!(
                    "{path}: `tp-semantic` must stay `optional = true` so default builds compile zero semantic code"
                ));
            }
        }
    }
    report("crate_layout::optional_semantic", &failures);
}

#[test]
fn pure_kernel_has_no_io_deps_and_tiktoken_is_isolated() {
    let forbidden_pure = [
        "rusqlite",
        "libc",
        "imara-diff",
        "tiktoken-rs",
        "toml",
        "fs2",
        "notify",
        "clap",
        "pulldown-cmark",
        "sha2",
        "tp-runtime",
    ];
    let mut failures: Vec<String> = Vec::new();
    for manifest in [
        "crates/tp-kernel/Cargo.toml",
        "crates/tp-board-domain/Cargo.toml",
    ] {
        for dep in normal_dependencies(&read(manifest)) {
            if forbidden_pure.contains(&dep.as_str()) {
                failures.push(format!("{manifest}: forbidden I/O or runtime dep `{dep}`"));
            }
        }
    }
    let members = workspace_members(&read(WORKSPACE_MANIFEST));
    for path in std::iter::once(WORKSPACE_MANIFEST.to_owned())
        .chain(members.iter().map(|m| format!("{m}/Cargo.toml")))
    {
        if path != "crates/tp-runtime/Cargo.toml"
            && normal_dependencies(&read(&path))
                .iter()
                .any(|d| d == "tiktoken-rs")
        {
            failures.push(format!(
                "{path}: `tiktoken-rs` must stay isolated to crates/tp-runtime"
            ));
        }
    }
    report("crate_layout::kernel_and_tiktoken_isolation", &failures);
}

#[test]
fn library_crates_use_typed_errors_instead_of_anyhow() {
    let members = workspace_members(&read(WORKSPACE_MANIFEST));
    let mut failures = Vec::new();
    for member in members {
        let manifest = format!("{member}/Cargo.toml");
        if normal_dependencies(&read(&manifest))
            .iter()
            .any(|dep| dep == "anyhow")
        {
            failures.push(format!(
                "{manifest}: library crates must use per-crate thiserror enums, reserving anyhow for the root CLI boundary; rust-standards rule 20"
            ));
        }
    }
    report("crate_layout::typed_library_errors", &failures);
}

#[test]
fn sync_locks_stay_on_std_sync_family() {
    let forbidden = ["parking_lot", "tokio"];
    let members = workspace_members(&read(WORKSPACE_MANIFEST));
    let mut failures = Vec::new();
    for path in std::iter::once(WORKSPACE_MANIFEST.to_owned())
        .chain(members.iter().map(|m| format!("{m}/Cargo.toml")))
    {
        for dep in normal_dependencies(&read(&path)) {
            if forbidden.contains(&dep.as_str()) {
                failures.push(format!(
                    "{path}: `{dep}` breaks single-lock-family standard (`std::sync` + `arc-swap`; rust-standards)"
                ));
            }
        }
    }
    report("crate_layout::std_sync_lock_family", &failures);
}
