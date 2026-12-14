//! Runtime workspace-root discovery, tracked file walking (`git ls-files`),
//! and shrink-only debt ratchets shared across standards gate tests.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Crates held to code-shape rules (`"."` is the root `trufflepig` crate).
pub const CODE_CRATES: &[&str] = &[
    ".",
    "crates/tp-board",
    "crates/tp-board-domain",
    "crates/tp-board-store",
    "crates/tp-board-web",
    "crates/tp-extract",
    "crates/tp-history",
    "crates/tp-index",
    "crates/tp-kernel",
    "crates/tp-runtime",
    "crates/tp-semantic",
    "crates/tp-standards",
    "crates/tp-test-support",
];

/// Violations found by a gate: debt-row key mapped to human-readable failure line.
pub type Found = BTreeMap<String, String>;

fn is_workspace_root(dir: &Path) -> bool {
    dir.join("Cargo.toml").is_file() && dir.join("crates/tp-standards/Cargo.toml").is_file()
}

fn find_workspace_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| is_workspace_root(dir))
        .map(Path::to_path_buf)
}

/// Workspace root resolved at runtime without baking `CARGO_MANIFEST_DIR`
/// into compiled code, keeping cross-worktree `sccache` hits intact.
pub fn repo_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        if let Ok(cwd) = std::env::current_dir()
            && let Some(found) = find_workspace_root(&cwd)
        {
            return found;
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(found) = find_workspace_root(&exe)
        {
            return found;
        }
        panic!("tp-standards: could not locate workspace root above cwd or test binary");
    })
}

/// Every file git tracks or would track (`--others --exclude-standard`) that
/// exists in the working tree, repo-relative and `/`-separated.
pub fn all_files() -> &'static BTreeSet<String> {
    static FILES: OnceLock<BTreeSet<String>> = OnceLock::new();
    FILES.get_or_init(|| {
        let out = Command::new("git")
            .current_dir(repo_root())
            .args([
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ])
            .output()
            .expect("tp-standards runs `git ls-files` inside the git checkout");
        assert!(
            out.status.success(),
            "git ls-files failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
            .split(|byte| *byte == 0)
            .filter(|raw| !raw.is_empty())
            .map(|raw| String::from_utf8_lossy(raw).into_owned())
            .filter(|path| repo_root().join(path).is_file())
            .collect()
    })
}

/// Tracked files outside build/vendor directories.
pub fn repo_files() -> impl Iterator<Item = &'static String> {
    all_files().iter().filter(|path| !is_exempt(path))
}

/// Build output and vendored node packages sit outside repository gates.
pub fn is_exempt(path: &str) -> bool {
    path.split('/')
        .any(|segment| matches!(segment, "target" | "node_modules"))
}

/// Crate directory owning `path` (`"crates/<name>"` or `"."` for root crate files).
pub fn crate_of(path: &str) -> Option<&'static str> {
    if let Some(rest) = path.strip_prefix("crates/") {
        let name = rest.split('/').next()?;
        let candidate = format!("crates/{name}");
        return CODE_CRATES
            .iter()
            .copied()
            .find(|krate| *krate == candidate);
    }
    if path.starts_with("src/")
        || path.starts_with("tests/")
        || path.starts_with("benches/")
        || path.starts_with("examples/")
        || path == "Cargo.toml"
        || path == "build.rs"
    {
        return Some(".");
    }
    None
}

/// Every `.rs` file belonging to any workspace crate.
pub fn crate_rust_files() -> impl Iterator<Item = &'static String> {
    repo_files().filter(|path| path.ends_with(".rs") && crate_of(path).is_some())
}

/// Repo-relative file contents.
pub fn read(path: &str) -> String {
    std::fs::read_to_string(repo_root().join(path))
        .unwrap_or_else(|error| panic!("read {path}: {error}"))
}

/// Newline count matching `wc -l`.
pub fn line_count(text: &str) -> usize {
    text.bytes().filter(|byte| *byte == b'\n').count()
}

/// Compare found violations with debt rows: an unlisted violation fails,
/// and a stale debt row whose violation disappeared also fails.
pub fn ratchet(found: &Found, listed: &[&str], fix: &str) -> Vec<String> {
    let listed: BTreeSet<&str> = listed.iter().copied().collect();
    let mut failures: Vec<String> = found
        .iter()
        .filter(|(key, _)| !listed.contains(key.as_str()))
        .map(|(_, line)| format!("{line} ({fix})"))
        .collect();
    for stale in listed.iter().filter(|key| !found.contains_key(**key)) {
        failures.push(format!(
            "{stale}: stale debt row, violation is gone (delete the row)"
        ));
    }
    failures
}

/// Compare exact per-key counts against a shrink-only debt table.
pub fn ratchet_counts(
    found: &BTreeMap<&str, usize>,
    listed: &[(&str, usize)],
    label: &str,
    fix: &str,
) -> Vec<String> {
    let listed_map: BTreeMap<&str, usize> = listed.iter().copied().collect();
    let mut failures = Vec::new();
    for (key, &count) in found {
        match listed_map.get(key) {
            Some(&allowed) if count == allowed => {}
            Some(&allowed) if count < allowed => failures.push(format!(
                "{key}: {count} {label}, debt row says {allowed} (lower the row to {count})"
            )),
            allowed => {
                let allowed = allowed.copied().unwrap_or(0);
                failures.push(format!("{key}: {count} {label}, {allowed} allowed ({fix})"));
            }
        }
    }
    for (key, &allowed) in &listed_map {
        if allowed > 0 && !found.contains_key(key) {
            failures.push(format!(
                "{key}: stale debt row ({allowed} {label}), none remain (delete the row)"
            ));
        }
    }
    failures
}

/// Fail the test with every collected violation listed cleanly.
pub fn report(gate: &str, failures: &[String]) {
    assert!(
        failures.is_empty(),
        "{gate} gate failed ({} violation(s)):\n  {}",
        failures.len(),
        failures.join("\n  ")
    );
}
