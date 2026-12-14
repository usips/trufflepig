//! Agent guides and design contracts (`AGENTS.md` §Comments and documentation):
//! at most 200 lines per guide or `docs/*.md`, no `@` imports, and no line-number
//! citations in `AGENTS.md`.

use regex::Regex;
use std::sync::OnceLock;
use tp_standards::repo_files::{line_count, read, repo_files, report};

const DOC_BUDGET_LINES: usize = 200;

fn line_cite_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\.(?:rs|py|sh|toml|js|ts|mjs):\d").expect("line cite regex"))
}

fn at_import_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*@[A-Za-z0-9_./-]+\.md\b").expect("at-import regex"))
}

fn guides() -> impl Iterator<Item = &'static String> {
    repo_files().filter(|path| *path == "AGENTS.md" || path.ends_with("/AGENTS.md"))
}

fn docs_of_record() -> impl Iterator<Item = &'static String> {
    repo_files().filter(|path| path.starts_with("docs/") && path.ends_with(".md"))
}

#[test]
fn every_guide_and_doc_of_record_is_within_200_lines() {
    let mut failures = Vec::new();
    for path in guides().chain(docs_of_record()) {
        let text = read(path);
        let lines = line_count(&text);
        if lines > DOC_BUDGET_LINES {
            failures.push(format!(
                "{path}: {lines} lines > {DOC_BUDGET_LINES} (split by responsibility; AGENTS.md)"
            ));
        }
        if at_import_regex().is_match(&text) {
            failures.push(format!(
                "{path}: uses `@` import syntax (use normal Markdown links; AGENTS.md)"
            ));
        }
    }
    report("docs::budget", &failures);
}

#[test]
fn guides_cite_no_source_line_numbers() {
    let mut failures = Vec::new();
    for path in guides() {
        for (index, line) in read(path).lines().enumerate() {
            if line_cite_regex().is_match(line) {
                failures.push(format!(
                    "{path}:{}: cites a line number (cite path:function instead; AGENTS.md)",
                    index + 1
                ));
            }
        }
    }
    report("docs::guides", &failures);
}
