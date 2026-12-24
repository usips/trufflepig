//! Lane states travel on the page but only an auditing caller receives them.
use super::emission::args;
use crate::cli::emission::execute;

#[test]
fn lines_pages_reach_readers_without_the_lane_line() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("a.rs"), "fn needle() {}\n").unwrap();
    let cache = scratch.path().join("cache");
    let words = args(
        &cache,
        &[
            "--no-workspace",
            "--format",
            "lines",
            "search",
            "sym:needle",
        ],
    );
    execute(
        &args(&cache, &["--no-workspace", "index"]),
        &mut Vec::new(),
        &mut Vec::new(),
    );
    let raw = crate::cli::run(&words).unwrap();
    assert!(
        raw.lines()
            .last()
            .unwrap()
            .contains("\"semantic\":\"not_requested\""),
        "{raw}"
    );
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    assert_eq!(execute(&words, &mut stdout, &mut stderr), 0);
    let page = String::from_utf8(stdout).unwrap();
    assert!(
        page.contains("a.rs:1-1") && page.contains("coverage: "),
        "{page}"
    );
    assert!(!page.contains("lanes: "), "{page}");
}
