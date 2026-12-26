use super::*;
use crate::cli::{emission::execute, emitted_evidence::capture_emitted};
use crate::diagnostics::{Operation, Outcome, RequestEvent};
use std::{fs, os::unix::fs::symlink, path::Path};
use tp_kernel::request_context::RequestContext;

struct Output {
    stdout: String,
    stderr: String,
}

fn show(root: &Path, flags_and_words: &[&str], expected: i32) -> Output {
    let cache = if flags_and_words.contains(&"--workspace") {
        root.with_file_name("unused-cache")
    } else {
        root.join("unused-cache")
    };
    let mut args = vec![
        "--root".to_owned(),
        root.display().to_string(),
        "--cache".to_owned(),
        cache.display().to_string(),
        "--diagnostics".to_owned(),
        "off".to_owned(),
    ];
    args.extend(flags_and_words.iter().copied().map(str::to_owned));
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let status = execute(&args, &mut stdout, &mut stderr);
    let stdout = String::from_utf8(stdout).unwrap();
    let stderr = String::from_utf8(stderr).unwrap();
    assert_eq!(status, expected, "{stdout}\n{stderr}");
    Output { stdout, stderr }
}

#[test]
fn lines_preserve_ranges_duplicates_and_verification_for_each_path() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path();
    fs::write(root.join("a b"), "first\nsecond\n").unwrap();
    fs::write(root.join("b"), "verified: false\n").unwrap();
    let output = show(
        root,
        &[
            "--no-workspace",
            "--format",
            "lines",
            "show",
            "path:a%20b:2-2",
            "path:b:1-1",
            "path:a%20b:1-1",
        ],
        0,
    );
    assert!(output.stderr.is_empty());
    assert_eq!(
        output.stdout,
        concat!(
            "a%20b lines 2-2\n2\tsecond\nverified: current file\n",
            "b lines 1-1\n1\tverified: false\nverified: current file\n",
            "a%20b lines 1-1\n1\tfirst\nverified: current file\n"
        )
    );
}

#[test]
fn each_json_page_keeps_its_budget_owner_and_revision_bound_cursor() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path();
    for member in ["home", "dep"] {
        let dir = root.join(member);
        fs::create_dir(&dir).unwrap();
        for name in ["a", "b"] {
            fs::write(dir.join(name), format!("{member} {name}\n").repeat(200)).unwrap();
        }
    }
    let workspace = root.join("trufflepig.workspace.toml");
    fs::write(
        &workspace,
        "[workspace]\nname='multi'\n[members.home]\npath='home'\n[members.dep]\npath='dep'\n",
    )
    .unwrap();
    let selected = root.join("home");
    let flags = [
        "--no-cache",
        "--workspace",
        workspace.to_str().unwrap(),
        "--member",
        "dep",
    ];
    let args = [
        flags.as_slice(),
        &["--json", "-b", "512", "show", "path:a", "path:b"],
    ]
    .concat();
    let output = show(&selected, &args, 0);
    assert!(OutputBudget::new(1024).unwrap().fits(&output.stdout));
    let value: Value = serde_json::from_str(&output.stdout).unwrap();
    let reads = value["reads"].as_array().unwrap();
    assert_eq!(reads.len(), 2);
    for (read, name) in reads.iter().zip(["a", "b"]) {
        assert!(OutputBudget::new(512).unwrap().fits(&read.to_string()));
        assert_eq!(read["source"], "current_file");
        assert_eq!(read["verified"], false);
        assert_eq!(read["member"], "dep");
        assert_eq!(read["workspace"], "multi");
        assert_eq!(read["path"], name);
        assert_eq!(read["lines"][0]["text"], format!("dep {name}\n"));
        assert_eq!(read["truncated"], true);
        assert!(read["next"].as_str().unwrap().starts_with("read:path:"));
    }
    let cursor = reads[1]["next"].as_str().unwrap();
    let next = [flags.as_slice(), &["show", cursor]].concat();
    fs::write(root.join("dep/b"), "replaced\n").unwrap();
    assert!(show(&selected, &next, 2).stderr.contains("stale_source"));
    assert!(!root.join("unused-cache").exists());
}

#[test]
fn failures_keep_later_pages_but_never_read_outside_the_checkout() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path().join("checkout");
    fs::create_dir(&root).unwrap();
    fs::write(scratch.path().join("outside"), "unavailable secret").unwrap();
    symlink("../outside", root.join("link")).unwrap();
    fs::write(root.join("local"), "zero\none\ntwo\n").unwrap();
    let cache = root.join("unused-cache");
    fs::create_dir(&cache).unwrap();
    let output = show(
        &root,
        &[
            "--no-cache",
            "--no-workspace",
            "show",
            "path:local:2-2",
            "path:../outside",
            "path:link",
            "path:absent",
            "path:local:3-3",
        ],
        2,
    );
    assert!(!output.stdout.contains("unavailable secret"));
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
    assert!(output.stderr.contains("3 path"));
    let value: Value = serde_json::from_str(&output.stdout).unwrap();
    let reads = value["reads"].as_array().unwrap();
    assert_eq!(reads.len(), 5);
    assert_eq!(reads[0]["lines"][0]["text"], "one\n");
    assert_eq!(reads[4]["lines"][0]["text"], "two\n");
    for read in &reads[1..4] {
        assert!(read["target"].as_str().unwrap().starts_with("path:"));
        assert!(read["error"].is_string());
        assert_eq!(read["verified"], false);
        assert!(read.get("lines").is_none());
    }
    let mut event = RequestEvent::new(
        RequestContext::new(None, None),
        Operation::Show,
        Outcome::Failure,
    );
    capture_emitted(
        &root,
        &output.stdout,
        &mut event,
        None,
        Some("path:local:2-2"),
    );
    assert_eq!(event.emitted.len(), 2);
    assert_eq!(event.emitted[0].start_byte, 5);
    assert_eq!(event.emitted[0].end_byte, 9);
    assert_eq!(event.emitted[1].start_byte, 9);
    assert_eq!(event.emitted[1].end_byte, 13);
}

#[test]
fn a_line_too_large_for_one_budget_does_not_consume_the_next() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path();
    fs::write(root.join("a"), "large ".repeat(500)).unwrap();
    fs::write(root.join("b"), "small\n").unwrap();
    let output = show(
        root,
        &[
            "--no-cache",
            "--no-workspace",
            "--format",
            "lines",
            "-b",
            "96",
            "show",
            "path:a",
            "path:b",
        ],
        2,
    );
    let (error, page) = output.stdout.split_once("b lines").unwrap();
    assert!(error.contains("budget_too_small"));
    assert!(error.ends_with("verified: false\n"));
    assert!(OutputBudget::new(96).unwrap().fits(error));
    assert!(page.ends_with("1\tsmall\nverified: current file\n"));
}

#[test]
fn invalid_batches_fail_before_emitting_any_source() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path();
    fs::write(root.join("a"), "private text\n").unwrap();
    for words in [
        &["show", "path:a", "sym:a"][..],
        &["show", "sym:a", "path:a"],
        &["show", "path:a", "read:path:cursor"],
        &["show", "path:a", "bare"],
        &["--side", "before", "show", "path:a", "path:a"],
        &["-b", "500001", "show", "path:a", "path:a"],
        &["-b", "1", "show", "path:a", "path:a"],
    ] {
        let args = [
            &["--no-cache", "--no-workspace", "--format", "lines"][..],
            words,
        ]
        .concat();
        let output = show(root, &args, 2);
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
    let mut args = vec!["--no-cache", "--no-workspace", "--format", "lines", "show"];
    args.extend(["path:a"; 8]);
    assert_eq!(
        show(root, &args, 0)
            .stdout
            .matches("verified: current file")
            .count(),
        8
    );
    args.push("path:a");
    assert!(show(root, &args, 2).stdout.is_empty());
}

#[test]
fn each_lines_page_continues_its_own_range() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path();
    for name in ["left", "right"] {
        fs::write(root.join(name), "data row\n".repeat(300)).unwrap();
    }
    let output = show(
        root,
        &[
            "--no-cache",
            "--no-workspace",
            "--format",
            "lines",
            "-b",
            "120",
            "show",
            "path:left:1-100",
            "path:right:101-300",
        ],
        0,
    );
    let pages = output
        .stdout
        .split_inclusive("verified: current file\n")
        .collect::<Vec<_>>();
    assert_eq!(pages.len(), 2);
    assert!(pages[0].starts_with("left lines 1-"));
    assert!(pages[0].contains("next: show path:left:"));
    assert!(pages[0].contains("-100\n"));
    assert!(pages[1].starts_with("right lines 101-"));
    assert!(pages[1].contains("next: show path:right:"));
    assert!(pages[1].contains("-300\n"));
    for page in pages {
        assert!(OutputBudget::new(120).unwrap().fits(page));
    }
}
