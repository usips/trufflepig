use super::words;
use crate::cli::emission::execute;
use std::{fs, path::Path, process::Command};

/// Use a real POSIX shell to parse only fixture-generated advice, then execute
/// those words through the same CLI as the failed request.
fn retry(args: &[String], expected: &str) -> serde_json::Value {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    assert_eq!(execute(args, &mut stdout, &mut stderr), 2, "{args:?}");
    let error = String::from_utf8(stderr).unwrap();
    if args.windows(2).any(|pair| pair == ["--format", "lines"]) {
        assert!(stdout.is_empty(), "{args:?}");
    } else if args.windows(2).any(|pair| pair == ["--format", "json"]) {
        let failure: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(failure["error"], error.trim_end(), "{failure}");
    }
    let command = error.split('`').nth_back(1).unwrap_or_default();
    assert!(command.contains(expected), "{args:?}: {error}");
    let parsed = Command::new("sh")
        .args(["-c", &format!("set -- {command}; printf '%s\\0' \"$@\"")])
        .output()
        .unwrap();
    assert!(parsed.status.success(), "{command}: {parsed:?}");
    let words = String::from_utf8(parsed.stdout).unwrap();
    let args: Vec<_> = words.split_terminator('\0').map(str::to_owned).collect();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = execute(&args, &mut stdout, &mut stderr);
    assert_eq!(code, 0, "{command}: {}", String::from_utf8_lossy(&stderr));
    serde_json::from_slice(&stdout).unwrap()
}

fn retry_arguments(directory: &Path) -> impl Fn(&[&str]) -> Vec<String> {
    let root = directory.join("reader's $(printf bad) checkout");
    for path in ["src/cli", "tests"] {
        fs::create_dir_all(root.join(path)).unwrap();
        fs::write(
            root.join(path).join("usage.rs"),
            "fn unknown_command_hint() {}\n",
        )
        .unwrap();
        fs::write(
            root.join(path).join("parse.py"),
            "def parse_lines_response():\n    pass\n",
        )
        .unwrap();
    }
    fs::write(root.join("src/cli/other.py"), "parse_lines_response\n").unwrap();
    move |extra: &[&str]| {
        let mut args = words(&[
            "--root",
            root.to_str().unwrap(),
            "--no-workspace",
            "--no-cache",
            "--no-daemon",
        ]);
        args.extend(words(extra));
        args
    }
}

#[test]
fn executable_retries_find_only_the_selected_source() {
    let scratch = tp_test_support::scratch_dir();
    let args = retry_arguments(scratch.path());
    for (extra, expected) in [
        (
            &[
                "search",
                "re:unknown_command_hint",
                "--glob",
                "src/cli/*.rs",
            ][..],
            "file:src/cli/*.rs",
        ),
        (
            &["search", "--path=src/cli", "re:unknown_command_hint"],
            "file:src/cli",
        ),
        (
            &["search", "re:unknown_command_hint", "--glob=!tests/*"],
            "-file:tests/*",
        ),
        (&["files", "src/cli/*.rs"], "file:src/cli/*.rs"),
        (
            &["files", "usage -file:tests/"],
            "usage -file:tests/ kind:file",
        ),
        (
            &["search", "usage -file:tests/", "--files"],
            "usage -file:tests/ kind:file",
        ),
        (
            &[
                "search",
                "re:unknown_command_hint file:src/cli/usage.rs",
                "--glob",
                "*.rs",
            ],
            "file:src/cli/usage.rs'",
        ),
        (&["files", "--glob", "src/cli/*.rs"], "file:src/cli/*.rs"),
        (
            &["files", "src/cli/", "--glob", "*.rs"],
            "file:src/cli/*.rs",
        ),
        (
            &[
                "search",
                "re:unknown_command_hint file:src/cli/",
                "--glob",
                "*.rs",
            ],
            "file:src/cli/*.rs",
        ),
        (
            &[
                "search",
                "re:unknown_command_hint file:src/",
                "--glob",
                "src/cli/*.rs",
            ],
            "file:src/cli/*.rs",
        ),
    ] {
        let page = retry(&args(extra), expected);
        let hits = page["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{extra:?}: {page}");
        assert!(
            hits[0]["file"]
                .as_str()
                .unwrap()
                .ends_with("src/cli/usage.rs"),
            "{extra:?}: {page}"
        );
    }
}

#[test]
fn symbol_and_path_retries_find_the_requested_text() {
    let scratch = tp_test_support::scratch_dir();
    let args = retry_arguments(scratch.path());
    for (extra, expected, target) in [
        (
            &[
                "show",
                "sym:parse_lines_response file:src/cli/parse.py lang:text",
            ][..],
            "re:parse_lines_response",
            "src/cli/parse.py",
        ),
        (
            &[
                "search",
                "sym:parse_lines_response lang:python file:src/cli/parse.py",
            ],
            "re:parse_lines_response",
            "src/cli/parse.py",
        ),
        (
            &["show", "path:old/other.py:3-5"],
            r"other\.py$ kind:file",
            "src/cli/other.py",
        ),
    ] {
        let page = retry(&args(extra), expected);
        let hits = page["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{extra:?}: {page}");
        assert!(
            hits[0]["file"].as_str().unwrap().ends_with(target),
            "{extra:?}: {page}"
        );
    }
    let page = retry(
        &args(&["show", "--path", "src/cli/parse.py", "--lines", "1"]),
        "show path:src/cli/parse.py:1",
    );
    assert_eq!(page["lines"][0]["text"], "def parse_lines_response():\n");
    let page = retry(
        &args(&["show", "path:src/cli/parse.py:99"]),
        "show path:src/cli/parse.py",
    );
    assert_eq!(page["lines"][0]["text"], "def parse_lines_response():\n");
}

#[test]
fn directory_retry_maps_the_path_without_its_requested_range() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "pub struct Needle;\n").unwrap();
    for format in ["lines", "json"] {
        let args = words(&[
            "--root",
            root.to_str().unwrap(),
            "--no-workspace",
            "--no-cache",
            "--no-daemon",
            "--format",
            format,
            "show",
            "path:src:1-5",
        ]);
        let page = retry(&args, "map src");
        assert_eq!(page["hits"].as_array().unwrap().len(), 1, "{page}");
        assert!(
            page["hits"][0]["file"]
                .as_str()
                .unwrap()
                .ends_with("/src/main.rs"),
            "{page}"
        );
    }
}

#[test]
fn workspace_retries_preserve_explicit_members_and_pin_implicit_home() {
    let scratch = tp_test_support::scratch_dir();
    for member in ["home", "other"] {
        let root = scratch.path().join(member);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/read.py"), "reader's.a+\n").unwrap();
        fs::write(root.join("src/decoy.py"), "reader'sXaaa\n").unwrap();
    }
    let config = scratch.path().join("routes.toml");
    fs::write(&config, "[workspace]\nname='hint-test'\n[members.home]\npath='home'\n[members.other]\npath='other'\n").unwrap();
    let root = scratch.path().join("home");
    let args = |extra: &[&str]| {
        let mut args = words(&[
            "--root",
            root.to_str().unwrap(),
            "--workspace",
            config.to_str().unwrap(),
            "--no-cache",
            "--no-daemon",
        ]);
        args.extend(words(extra));
        args
    };
    for (extra, expected, member) in [
        (
            &["show", "sym:reader's.a+ file:src/"][..],
            "ws:home",
            "home",
        ),
        (
            &["--member", "other", "show", "sym:reader's.a+ file:src/"],
            "--member other",
            "other",
        ),
        (
            &["search", "re:reader's\\.a\\+ in:other", "--path", "src/"],
            "in:other",
            "other",
        ),
        (
            &["search", "re:reader's\\.a\\+ in:src/"],
            "file:src/",
            "home",
        ),
    ] {
        let page = retry(&args(extra), expected);
        let hits = page["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{extra:?}: {page}");
        assert!(
            hits[0]["file"].as_str().unwrap().ends_with("/src/read.py"),
            "{extra:?}: {page}"
        );
        assert_eq!(hits[0]["member"], member, "{extra:?}: {page}");
    }
}
