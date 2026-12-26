use crate::cli::emission::*;
use std::io::{self, Write};

pub(super) fn args(cache: &std::path::Path, extra: &[&str]) -> Vec<String> {
    [
        vec![
            "--no-daemon".into(),
            "--root".into(),
            cache.parent().unwrap().join("root").display().to_string(),
            "--cache".into(),
            cache.display().to_string(),
        ],
        extra.iter().map(|s| s.to_string()).collect(),
    ]
    .concat()
}

#[test]
fn emission_handles_help_version_usage_and_zero_budget() {
    let scratch = tp_test_support::scratch_dir();
    std::fs::create_dir(scratch.path().join("root")).unwrap();
    let cache = scratch.path().join("cache");
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    assert_eq!(
        execute(&args(&cache, &["show"]), &mut stdout, &mut stderr),
        2
    );
    let response: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
    assert!(response.get("error").is_some());
    assert!(stdout.ends_with(b"\n"));
    // Help is complete plain text at the default budget, including the query summary.
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    assert_eq!(
        execute(&args(&cache, &["--help"]), &mut stdout, &mut stderr),
        0
    );
    let help = String::from_utf8(stdout).unwrap();
    assert!(!help.starts_with('{'));
    assert!(help.contains("Maximum serialized output budget"));
    assert!(help.contains("Run locally without starting or using a daemon"));
    assert!(help.contains("sym:NAME"));
    assert!(help.contains("show HANDLE"));
    assert!(help.ends_with('\n'));
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    assert_eq!(
        execute(&args(&cache, &["--version"]), &mut stdout, &mut stderr),
        0
    );
    assert!(
        String::from_utf8(stdout)
            .unwrap()
            .starts_with("trufflepig ")
    );
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    execute(
        &args(&cache, &["--budget", "0", "show"]),
        &mut stdout,
        &mut stderr,
    );
    assert!(stdout.is_empty());
}

#[test]
fn emission_usage_errors_are_complete_plain_text_under_any_budget() {
    let scratch = tp_test_support::scratch_dir();
    std::fs::create_dir(scratch.path().join("root")).unwrap();
    let cache = scratch.path().join("cache");
    for extra in [vec!["--unknown-option"], vec!["-b", "1", "--page", "2"]] {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        assert_eq!(execute(&args(&cache, &extra), &mut stdout, &mut stderr), 2);
        let text = String::from_utf8(stdout).unwrap();
        assert!(text.starts_with("error: unexpected argument"), "{text}");
        assert!(text.contains("Usage: trufflepig"));
        assert!(!text.contains("budget_too_small"));
        // Wrappers classify usage failures from the stderr copy.
        assert_eq!(String::from_utf8(stderr).unwrap(), text);
    }
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    execute(&args(&cache, &["--page", "2"]), &mut stdout, &mut stderr);
    assert!(
        String::from_utf8(stdout)
            .unwrap()
            .ends_with("tip: page with `more CURSOR`, the footer's `next: more CURSOR` line\n")
    );
}

#[test]
fn emission_help_verb_prints_the_help_text() {
    let scratch = tp_test_support::scratch_dir();
    std::fs::create_dir(scratch.path().join("root")).unwrap();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    assert_eq!(
        execute(
            &args(&scratch.path().join("cache"), &["help"]),
            &mut stdout,
            &mut stderr
        ),
        0
    );
    let help = String::from_utf8(stdout).unwrap();
    assert!(help.contains("-file:PATH") && help.contains("more CURSOR"));
    assert!(help.contains("-n N") && help.contains("show path:FILE:START-END"));
}

#[test]
fn emission_budget_error_is_empty_on_stdout_and_actionable_on_stderr() {
    let scratch = tp_test_support::scratch_dir();
    std::fs::create_dir(scratch.path().join("root")).unwrap();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());

    assert_eq!(
        execute(
            &args(&scratch.path().join("cache"), &["--budget", "1"]),
            &mut stdout,
            &mut stderr,
        ),
        2
    );
    assert!(stdout.is_empty());
    let message = String::from_utf8(stderr).unwrap();
    assert!(message.contains("budget_too_small"));
    assert!(message.contains("retry with -b 2000"));
}

#[test]
fn budget_retry_hint_uses_effective_budget_and_respects_maximum() {
    let scratch = tp_test_support::scratch_dir();
    std::fs::create_dir(scratch.path().join("root")).unwrap();
    let cache = scratch.path().join("cache");

    let default_board_show = args(&cache, &["board", "show", "P10"]);
    assert_eq!(
        crate::cli::parse(&default_board_show).unwrap().budget,
        4_000
    );
    assert_eq!(
        crate::cli::emission::retry_hint_for_args(&default_board_show, 600),
        "retry with -b 8000"
    );

    let explicit_board_budget = args(&cache, &["--budget", "1000", "board", "show", "P10"]);
    assert_eq!(
        crate::cli::emission::retry_hint_for_args(&explicit_board_budget, 600),
        "retry with -b 2000"
    );

    let maximum = tp_kernel::output_format::MAX_BUDGET;
    assert_eq!(
        crate::cli::emission::retry_hint(maximum - 1),
        format!("retry with -b {maximum}")
    );
    assert_eq!(
        crate::cli::emission::retry_hint(maximum),
        format!("maximum budget is {maximum}; narrow the request")
    );
}

#[test]
fn emission_warming_read_refusal_names_index_free_reads() {
    let scratch = tp_test_support::scratch_dir();
    let cache = scratch.path().join("cache");
    let warming =
        anyhow::anyhow!(coded!(IndexWarming, "initial index is not published")).context("daemon");
    let hint = |extra: &[&str]| {
        let options = crate::cli::parse(&args(&cache, extra)).unwrap();
        crate::cli::emission::warming_read_hint(&options, &warming)
    };
    let map = hint(&["map", "src/lib.rs"]).expect("map refusal carries a hint");
    assert!(
        map.contains("show path:FILE") && map.contains("--no-cache"),
        "{map}"
    );
    assert!(hint(&["search", "re:needle"]).is_some());
    assert!(hint(&["--no-cache", "map", "src/lib.rs"]).is_none());
    assert!(hint(&["status"]).is_none());
    let other = anyhow::anyhow!(coded!(TimedOut, "query deadline expired"));
    let options = crate::cli::parse(&args(&cache, &["map", "src/lib.rs"])).unwrap();
    assert!(crate::cli::emission::warming_read_hint(&options, &other).is_none());
}

#[test]
fn emission_unknown_command_is_usage_failure() {
    let scratch = tp_test_support::scratch_dir();
    std::fs::create_dir(scratch.path().join("root")).unwrap();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());

    assert_eq!(
        execute(
            &args(&scratch.path().join("cache"), &["bogus"]),
            &mut stdout,
            &mut stderr,
        ),
        2
    );
    let response: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
    assert!(
        response["error"]
            .as_str()
            .unwrap()
            .contains("unknown_command")
    );
    assert!(
        String::from_utf8(stderr)
            .unwrap()
            .contains("unknown_command")
    );
    for (verb, hint) in [
        ("next", "page with `more CURSOR`"),
        ("page", "page with `more CURSOR`"),
        ("000000000000@20", "--no-daemon more 000000000000@20`"),
    ] {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        execute(
            &args(&scratch.path().join("cache"), &[verb]),
            &mut stdout,
            &mut stderr,
        );
        let response: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
        assert!(
            response["error"].as_str().unwrap().contains(hint),
            "{response}"
        );
    }
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    assert_eq!(
        execute(
            &args(&scratch.path().join("cache"), &["search", "bogus"]),
            &mut stdout,
            &mut stderr
        ),
        0
    );
    let response: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
    assert!(response["hits"].as_array().unwrap().is_empty());
    assert!(stderr.is_empty());
}

struct PartialWriter {
    accepted: usize,
}
impl Write for PartialWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.accepted > 0 {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let count = bytes.len().min(7);
        self.accepted += count;
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn emission_broken_pipe_returns_failure_without_retry() {
    let scratch = tp_test_support::scratch_dir();
    std::fs::create_dir(scratch.path().join("root")).unwrap();
    let mut writer = PartialWriter { accepted: 0 };
    assert_eq!(
        execute(
            &args(&scratch.path().join("cache"), &["--version"]),
            &mut writer,
            &mut Vec::new()
        ),
        2
    );
    assert_eq!(writer.accepted, 7);
}

#[test]
fn lines_format_failures_print_once_on_stderr() {
    let scratch = tp_test_support::scratch_dir();
    std::fs::create_dir(scratch.path().join("root")).unwrap();
    let cache = scratch.path().join("cache");
    for (extra, expected) in [
        (&["--format", "lines", "show"][..], "usage"),
        (
            &["--format", "lines", "search", "door", "--path", "ui"],
            "--no-daemon search 'door file:ui'`",
        ),
    ] {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = execute(&args(&cache, extra), &mut stdout, &mut stderr);
        assert_eq!(code, 2);
        assert!(stdout.is_empty(), "{}", String::from_utf8_lossy(&stdout));
        let message = String::from_utf8(stderr).unwrap();
        assert!(message.contains(expected), "{message}");
        if extra.contains(&"--path") {
            assert!(
                message.contains("`--root ") && message.contains(" --cache "),
                "{message}"
            );
        }
        assert!(
            !message.contains("to pass '--path' as a value"),
            "{message}"
        );
    }
}
