use crate::cli;
use serde_json::Value;
use std::{fs, path::Path};
use tp_index::store::Store;

mod symbol_show_tests;

fn args(root: &Path, cache: &Path, extra: &[&str]) -> Vec<String> {
    let mut args = vec![
        "--root".into(),
        root.display().to_string(),
        "--cache".into(),
        cache.display().to_string(),
        "--no-workspace".into(),
        "--budget".into(),
        "4000".into(),
    ];
    args.extend(extra.iter().map(|word| (*word).to_owned()));
    args
}

#[test]
fn cache_free_emission_creates_no_cache_even_with_default_diagnostics() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path().join("repo");
    let cache = scratch.path().join("absent-cache");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("lib.rs"), "pub fn explicit_locator() {}\n").unwrap();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let result = cli::emission::execute(
        &args(
            &root,
            &cache,
            &["--no-cache", "search", "sym:explicit_locator"],
        ),
        &mut stdout,
        &mut stderr,
    );
    assert_eq!(result, 0, "{}", String::from_utf8_lossy(&stderr));
    let page: Value = serde_json::from_slice(&stdout).unwrap();
    assert!(!page["hits"].as_array().unwrap().is_empty(), "{page}");
    let handle = page["hits"][0]["handle"].as_str().unwrap();
    let shown = cli::run(&args(&root, &cache, &["--no-cache", "show", handle])).unwrap();
    assert!(shown.contains("explicit_locator"), "{shown}");
    assert!(
        !cache.exists(),
        "explicit no-cache must not create diagnostics, indexes, result sets or probes"
    );
}

#[test]
fn cache_free_lookup_preserves_an_unusable_selected_cache_path() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path().join("repo");
    let cache = scratch.path().join("cache-file");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("lib.rs"), "pub struct LocatedHere;\n").unwrap();
    fs::write(&cache, b"keep selected cache identity").unwrap();
    for command in [
        vec!["search", "sym:LocatedHere"],
        vec!["map", "lib.rs"],
        vec!["refs", "LocatedHere"],
    ] {
        let mut extra = vec!["--no-daemon", "--diagnostics", "off"];
        extra.extend(command);
        let output = cli::run(&args(&root, &cache, &extra)).unwrap();
        let page: Value = serde_json::from_str(&output).unwrap();
        assert!(!page["hits"].as_array().unwrap().is_empty(), "{page}");
        assert_eq!(page["cache_fallback"]["cache"], cache.display().to_string());
        assert_eq!(page["cache_fallback"]["status"], "index_cache_unavailable");
        assert_eq!(fs::read(&cache).unwrap(), b"keep selected cache identity");
    }
}

#[test]
fn post_dispatch_result_corruption_does_not_start_current_source_fallback() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path().join("repo");
    let cache = scratch.path().join("cache");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("lib.rs"), "pub fn indexed_locator() {}\n").unwrap();
    Store::open(&root, &cache).unwrap().index().unwrap();
    fs::write(cache.join("results.sqlite3"), b"invalid sqlite database").unwrap();
    for verb in ["search", "show"] {
        let error = cli::run(&args(
            &root,
            &cache,
            &[
                "--no-daemon",
                "--diagnostics",
                "off",
                verb,
                "sym:indexed_locator",
            ],
        ))
        .unwrap_err();
        assert!(format!("{error:#}").contains("not a database"), "{error:#}");
    }
    assert_eq!(
        fs::read(cache.join("results.sqlite3")).unwrap(),
        b"invalid sqlite database"
    );
}

#[test]
fn cache_free_option_rejects_index_only_commands_before_cache_access() {
    let scratch = tp_test_support::scratch_dir();
    let cache = scratch.path().join("absent-cache");
    for command in [vec!["ctx", "saved:1"], vec!["index"]] {
        let mut extra = vec!["--no-cache"];
        extra.extend(command);
        let error = cli::run(&args(scratch.path(), &cache, &extra)).unwrap_err();
        assert!(error.to_string().contains("invalid_options"), "{error:#}");
        assert!(
            error.to_string().contains("show sym:NAME"),
            "the refusal names the supported source reads: {error:#}"
        );
        assert!(!cache.exists());
    }
}

#[test]
fn cache_free_refs_and_directory_map_answer_from_current_bytes() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path().join("repo");
    let cache = scratch.path().join("absent-cache");
    fs::create_dir_all(root.join("src/stream")).unwrap();
    fs::write(root.join("src/stream/a.rs"), "pub fn wired() {}\n").unwrap();
    fs::write(root.join("src/stream/b.rs"), "fn use_it() { wired(); }\n").unwrap();
    let refs = cli::run(&args(&root, &cache, &["--no-cache", "refs", "wired"])).unwrap();
    let page: Value = serde_json::from_str(&refs).unwrap();
    assert_eq!(page["hits"].as_array().unwrap().len(), 2, "{page}");
    assert_eq!(page["coverage"]["complete"], true, "{page}");
    let handle = page["hits"][1]["handle"].as_str().unwrap();
    let shown = cli::run(&args(&root, &cache, &["--no-cache", "show", handle])).unwrap();
    assert!(shown.contains("use_it"), "{shown}");

    let map = cli::run(&args(&root, &cache, &["--no-cache", "map", "src/stream"])).unwrap();
    let page: Value = serde_json::from_str(&map).unwrap();
    let names: Vec<_> = page["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["wired", "use_it"], "{page}");
    assert!(
        page["hits"][1]["file"]
            .as_str()
            .unwrap()
            .ends_with("src/stream/b.rs")
    );
    assert!(!cache.exists());
}
