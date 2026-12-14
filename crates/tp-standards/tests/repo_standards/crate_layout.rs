//! Workspace crate placement, naming, pinned binary names, and dependency-edge
//! allow-list (`rust-standards` rules 11–13, `docs/DESIGN.md`).

use std::collections::BTreeSet;
use tp_standards::repo_files::{Found, all_files, ratchet, read, report};

const WORKSPACE_MANIFEST: &str = "Cargo.toml";
const FORBIDDEN_SUFFIXES: &[&str] = &["-common", "-core", "-shared", "-util"];

/// Zero grandfathered forbidden-suffix crates (retired when `tp-core` split into `tp-kernel` + `tp-runtime`).
const GRANDFATHERED_SUFFIXES: &[&str] = &[];

/// Explicit intra-workspace `[dependencies]` allow-list (`(from_package, to_package)`).
/// Every new workspace dependency edge must be intentionally added here.
const ALLOWED_EDGES: &[(&str, &str)] = &[
    ("tp-board", "tp-kernel"),
    ("tp-board", "tp-runtime"),
    ("tp-history", "tp-extract"),
    ("tp-history", "tp-index"),
    ("tp-history", "tp-kernel"),
    ("tp-history", "tp-runtime"),
    ("tp-index", "tp-extract"),
    ("tp-index", "tp-kernel"),
    ("tp-index", "tp-runtime"),
    ("tp-index", "tp-semantic"),
    ("tp-runtime", "tp-kernel"),
    ("tp-semantic", "tp-kernel"),
    ("tp-semantic", "tp-runtime"),
    ("tp-test-support", "tp-kernel"),
    ("trufflepig", "tp-board"),
    ("trufflepig", "tp-extract"),
    ("trufflepig", "tp-history"),
    ("trufflepig", "tp-index"),
    ("trufflepig", "tp-kernel"),
    ("trufflepig", "tp-runtime"),
    ("trufflepig", "tp-semantic"),
];

fn workspace_members(manifest: &str) -> Vec<String> {
    let mut members = Vec::new();
    let mut in_members = false;
    for raw in manifest.lines() {
        let line = raw.split_once('#').map_or(raw, |(code, _)| code).trim();
        if line.starts_with("members") && line.contains('[') {
            in_members = true;
            if line.contains(']') {
                in_members = false;
            }
            continue;
        }
        if in_members {
            if line.starts_with(']') {
                break;
            }
            for token in line.split(',') {
                let item = token.trim().trim_matches('"');
                if !item.is_empty() {
                    members.push(item.to_owned());
                }
            }
        }
    }
    members
}

fn package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for raw in manifest.lines() {
        let line = raw.split_once('#').map_or(raw, |(code, _)| code).trim();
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
                return Some(name.to_owned());
            }
        }
    }
    None
}

fn normal_dependencies(manifest: &str) -> Vec<String> {
    let mut deps = Vec::new();
    let mut in_deps = false;
    for raw in manifest.lines() {
        let line = raw.split_once('#').map_or(raw, |(code, _)| code).trim();
        if line.starts_with('[') {
            in_deps = line == "[dependencies]";
            continue;
        }
        if in_deps
            && !line.is_empty()
            && let Some((lhs, _)) = line.split_once('=')
        {
            let dep = lhs.trim().trim_end_matches(".workspace").trim();
            if !dep.is_empty() {
                deps.push(dep.to_owned());
            }
        }
    }
    deps
}

#[test]
fn workspace_crates_match_directories_and_pin_binaries() {
    let mut failures = Vec::new();
    let root_manifest = read(WORKSPACE_MANIFEST);
    let members = workspace_members(&root_manifest);
    assert!(!members.is_empty(), "workspace members list is empty");

    if all_files().contains("src/main.rs") && !root_manifest.contains("[[bin]]") {
        failures.push(format!(
            "{WORKSPACE_MANIFEST}: has src/main.rs without an explicit `[[bin]]` entry"
        ));
    }

    for member in &members {
        let Some(dir_name) = member.strip_prefix("crates/") else {
            failures.push(format!(
                "{member}: workspace member must live under crates/<package-name> (rust-standards)"
            ));
            continue;
        };
        let manifest_path = format!("{member}/Cargo.toml");
        if !all_files().contains(&manifest_path) {
            failures.push(format!("{manifest_path}: listed member missing Cargo.toml"));
            continue;
        }
        let manifest = read(&manifest_path);
        match package_name(&manifest) {
            Some(pkg) if pkg == dir_name => {}
            Some(pkg) => failures.push(format!(
                "{manifest_path}: package name `{pkg}` does not match directory `{dir_name}`"
            )),
            None => failures.push(format!("{manifest_path}: missing `[package] name`")),
        }
        let main_rs = format!("{member}/src/main.rs");
        if all_files().contains(&main_rs) && !manifest.contains("[[bin]]") {
            failures.push(format!(
                "{manifest_path}: has src/main.rs without an explicit `[[bin]]` entry"
            ));
        }
    }

    for path in all_files() {
        if let Some((top, file)) = path.split_once('/')
            && file == "Cargo.toml"
        {
            failures.push(format!(
                "{path}: crate sits in repo root; move it under crates/{top}"
            ));
        }
    }

    report("crate_layout::placement", &failures);
}

#[test]
fn workspace_crates_avoid_forbidden_drawer_suffixes() {
    let mut found = Found::new();
    let members = workspace_members(&read(WORKSPACE_MANIFEST));
    for member in &members {
        let manifest_path = format!("{member}/Cargo.toml");
        if !all_files().contains(&manifest_path) {
            continue;
        }
        if let Some(pkg) = package_name(&read(&manifest_path))
            && let Some(suffix) = FORBIDDEN_SUFFIXES.iter().find(|s| pkg.ends_with(**s))
        {
            found.insert(
                manifest_path.clone(),
                format!("{manifest_path}: `{pkg}` uses forbidden drawer suffix `{suffix}`"),
            );
        }
    }
    let failures = ratchet(
        &found,
        GRANDFATHERED_SUFFIXES,
        "name crates <prefix>-<domain>[-<concern>]; rust-standards rule 11",
    );
    report("crate_layout::forbidden_suffixes", &failures);
}

#[test]
fn workspace_dependency_edges_stay_within_allow_list() {
    let root_manifest = read(WORKSPACE_MANIFEST);
    let members = workspace_members(&root_manifest);
    let mut manifests = vec![WORKSPACE_MANIFEST.to_owned()];
    manifests.extend(members.iter().map(|m| format!("{m}/Cargo.toml")));

    let mut workspace_pkgs: BTreeSet<String> = BTreeSet::new();
    for path in &manifests {
        if let Some(pkg) = package_name(&read(path)) {
            workspace_pkgs.insert(pkg);
        }
    }

    let allowed: BTreeSet<(&str, &str)> = ALLOWED_EDGES.iter().copied().collect();
    let mut actual: BTreeSet<(String, String)> = BTreeSet::new();
    let mut failures = Vec::new();
    for path in &manifests {
        let text = read(path);
        let Some(pkg) = package_name(&text) else {
            continue;
        };
        for dep in normal_dependencies(&text) {
            if workspace_pkgs.contains(&dep) {
                actual.insert((pkg.clone(), dep.clone()));
                if !allowed.contains(&(pkg.as_str(), dep.as_str())) {
                    failures.push(format!(
                        "{path}: unexpected workspace edge `{pkg} -> {dep}` (review architecture and update ALLOWED_EDGES; rust-standards)"
                    ));
                }
            }
        }
    }
    for (from, to) in &allowed {
        if !actual.contains(&((*from).to_owned(), (*to).to_owned())) {
            failures.push(format!(
                "stale ALLOWED_EDGES entry `{from} -> {to}` (delete removed edge)"
            ));
        }
    }
    report("crate_layout::edges", &failures);
}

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
    let kernel_deps = normal_dependencies(&read("crates/tp-kernel/Cargo.toml"));
    let forbidden_kernel = [
        "rusqlite",
        "libc",
        "imara-diff",
        "tiktoken-rs",
        "toml",
        "fs2",
        "notify",
    ];
    let mut failures: Vec<String> = kernel_deps
        .iter()
        .filter(|dep| forbidden_kernel.contains(&dep.as_str()))
        .map(|dep| format!("crates/tp-kernel/Cargo.toml: forbidden I/O or runtime dep `{dep}`"))
        .collect();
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
